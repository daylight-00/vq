//! Static terminal views. The line-oriented and JSON renderers remain independent.
use crate::{Cli, row::Row};
use std::{
    collections::BTreeSet,
    io::{self, IsTerminal},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[derive(Clone, Copy, Default, PartialEq, clap::ValueEnum)]
pub enum Color {
    #[default]
    Auto,
    Always,
    Never,
}

#[derive(Clone, Copy, Default, PartialEq, clap::ValueEnum)]
pub enum Theme {
    #[default]
    Dark,
    Light,
}

#[derive(Clone, Copy)]
enum Depth {
    Off,
    Basic,
    Indexed,
    Rgb,
}

impl Depth {
    fn detect(color: Color) -> Self {
        let term = std::env::var("TERM").unwrap_or_default();
        if color == Color::Never
            || (color == Color::Auto
                && (!io::stdout().is_terminal()
                    || std::env::var_os("NO_COLOR").is_some()
                    || term == "dumb"))
        {
            return Self::Off;
        }
        match std::env::var("COLORTERM").as_deref() {
            Ok("truecolor" | "24bit") => Self::Rgb,
            _ if term.ends_with("-direct") => Self::Rgb,
            _ if term.contains("256color") || color == Color::Always => Self::Indexed,
            _ => Self::Basic,
        }
    }
}

// ANSI fallback, then xterm index and RGB for each background.
#[derive(Clone, Copy)]
struct Ink(&'static str, (u8, [u8; 3]), (u8, [u8; 3]));
const HEAD: Ink = Ink("1;36", (117, [116, 211, 255]), (25, [10, 83, 148]));
const GOOD: Ink = Ink("1;32", (121, [113, 239, 173]), (22, [0, 103, 64]));
const AVAILABLE: Ink = Ink("32", GOOD.1, GOOD.2);
const MODEL_FREE: Ink = Ink("97", (231, [255, 255, 255]), (16, [0, 0, 0]));
const MODEL_BUSY: Ink = Ink("90", (243, [116, 123, 136]), (245, [128, 134, 145]));
const BADGE: Ink = Ink("7;32", GOOD.1, GOOD.2);
const WARN: Ink = Ink("1;33", (222, [255, 211, 114]), (94, [134, 81, 0]));
const HOT: Ink = Ink("33", (209, [255, 150, 95]), (130, [164, 66, 0]));
const BAD: Ink = Ink("1;31", (210, [255, 127, 146]), (124, [178, 32, 61]));
const MINE: Ink = Ink("1;35", (219, [251, 177, 232]), (126, [144, 35, 120]));
const ARCH: Ink = Ink("35", (147, [184, 176, 255]), (55, [92, 55, 166]));
const DIM: Ink = Ink("2", (246, [150, 163, 184]), (240, [91, 102, 122]));
const RULE: Ink = Ink("2", (240, [79, 93, 116]), (248, [166, 178, 196]));
const BOLD: Ink = Ink("1", (0, [0; 3]), (0, [0; 3]));
const PLAIN: Ink = Ink("", (0, [0; 3]), (0, [0; 3]));

pub struct Screen {
    pub output: String,
    width: usize,
    color: Depth,
    theme: Theme,
}

fn clean(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}
fn split(text: &str, width: usize) -> Vec<&str> {
    let mut lines = vec![];
    let (mut start, mut n) = (0, 0);
    for (pos, c) in text.char_indices() {
        let size = c.width().unwrap_or(0);
        if n + size > width && pos > start {
            let chunk = &text[start..pos];
            let boundary = chunk
                .rfind([' ', ','])
                .map(|i| i + 1)
                .filter(|&i| !chunk[..i].trim().is_empty())
                .unwrap_or(chunk.len());
            lines.push(chunk[..boundary].trim_end());
            start += boundary;
            n = text[start..pos].width();
            if n + size > width {
                lines.push(&text[start..pos]);
                start = pos;
                n = 0;
            }
        }
        n += size;
    }
    lines.push(&text[start..]);
    lines
}
pub(crate) fn meter(used: u64, total: u64, blocked: u64, len: usize) -> String {
    if total == 0 {
        return String::new();
    }
    // Reserve one cell for each nonempty state when there is room.
    let free = total.saturating_sub(used.saturating_add(blocked));
    let mark = |n| usize::from(n > 0 && len >= 3);
    let scale = |n: u64| ((n as u128 * len as u128 + total as u128 / 2) / total as u128) as usize;
    let busy = scale(used).clamp(mark(used), len - mark(blocked) - mark(free));
    let end = scale(total - free).clamp(busy + mark(blocked), len - mark(free));
    format!(
        "{}{}{}",
        "█".repeat(busy),
        "×".repeat(end - busy),
        "░".repeat(len - end)
    )
}

impl Screen {
    pub fn new(args: &Cli) -> Self {
        let width = args
            .width
            .or_else(|| terminal_size::terminal_size().map(|(w, _)| w.0))
            .or_else(|| std::env::var("COLUMNS").ok()?.parse().ok())
            .unwrap_or(100);
        Self {
            output: String::new(),
            width: usize::from(width.clamp(16, 512)),
            color: Depth::detect(args.color),
            theme: args.theme,
        }
    }
    fn paint(&mut self, s: &str, ink: Ink) {
        use std::fmt::Write;
        if matches!(self.color, Depth::Off) || ink.0.is_empty() || s.is_empty() {
            self.output.push_str(s);
            return;
        }
        let (index, [r, g, b]) = if self.theme == Theme::Light {
            ink.2
        } else {
            ink.1
        };
        let weight = ink
            .0
            .rsplit_once(';')
            .map_or("", |(attrs, _)| &ink.0[..=attrs.len()]);
        match self.color {
            Depth::Rgb if ink.0 != "1" => write!(self.output, "\x1b[{weight}38;2;{r};{g};{b}m"),
            Depth::Indexed if ink.0 != "1" => write!(self.output, "\x1b[{weight}38;5;{index}m"),
            _ => write!(self.output, "\x1b[{}m", ink.0),
        }
        .unwrap();
        self.output.push_str(s);
        self.output.push_str("\x1b[0m");
    }
    fn line(&mut self, s: &str, style: Ink) {
        for l in split(&clean(s), self.width) {
            self.paint(l, style);
            self.output.push('\n')
        }
    }
    pub fn title(&mut self, name: &str, summary: &str) {
        if !self.output.is_empty() {
            self.output.push('\n')
        }
        let title = format!("▎{}", clean(name));
        let summary = clean(summary);
        let gap = self.width.saturating_sub(title.width() + summary.width());
        if gap >= 2 {
            self.paint(&title, HEAD);
            self.output.push_str(&" ".repeat(gap));
            self.paint(&summary, BOLD);
            self.output.push('\n');
        } else {
            self.line(&title, HEAD);
            self.line(&summary, BOLD);
        }
    }

    pub fn model_bar_width(&self, nodes: bool) -> usize {
        match self.width.saturating_sub(if nodes { 20 } else { 0 }) {
            120.. => 12,
            98.. => 9,
            80.. => 6,
            _ => 0,
        }
    }

    fn paint_meter(&mut self, bar: &str, muted: bool) {
        let rest = bar.trim_start_matches('█');
        let idle = rest.trim_start_matches('×');
        let busy = &bar[..bar.len() - rest.len()];
        let style = match 100 * busy.width() / bar.width().max(1) {
            95.. => BAD,
            80.. => HOT,
            50.. => WARN,
            _ => GOOD,
        };
        self.paint(busy, if muted { DIM } else { style });
        self.paint(&rest[..rest.len() - idle.len()], WARN);
        self.paint(idle, RULE);
    }

    // Keep exact values. Wrap the widest fields first and use labelled lines
    // when even the headings would overflow the available columns.
    pub fn grid(&mut self, headers: &[&str], mut rows: Vec<Vec<String>>) {
        if rows.is_empty() {
            return;
        }
        let is_model = headers.starts_with(&["MODEL", "ARCH"]);
        let mut safe_headers: Vec<_> = headers.iter().map(|h| clean(h)).collect();
        if is_model && self.width < 110 && rows.iter().all(|row| row[0].starts_with("NVIDIA ")) {
            safe_headers[0] = "NVIDIA MODEL".into();
            for row in &mut rows {
                row[0].drain(.."NVIDIA ".len());
            }
        }
        let headers: Vec<_> = safe_headers.iter().map(String::as_str).collect();
        let mut widths: Vec<_> = headers.iter().map(|h| h.width()).collect();
        for row in &mut rows {
            debug_assert_eq!(row.len(), headers.len());
            for (v, w) in row.iter_mut().zip(&mut widths) {
                *v = clean(v);
                *w = (*w).max(v.width());
            }
        }
        let gap = if self.width < 72 || (is_model && self.width < 110) {
            1
        } else {
            2
        };
        let space = self.width.saturating_sub((widths.len() - 1) * gap);
        let bar = |s: &str| matches!(s, "LOAD" | "CPU USE" | "GPU USE" | "VRAM USE");
        let min: Vec<_> = headers
            .iter()
            .zip(&widths)
            .map(|(h, w)| if bar(h) { *w } else { h.width().max(3) })
            .collect();
        if min.iter().sum::<usize>() > space {
            for row in rows {
                let values = headers
                    .iter()
                    .zip(row)
                    .filter(|(_, v)| !v.is_empty())
                    .map(|(h, v)| format!("{h} {v}"))
                    .collect::<Vec<_>>()
                    .join("  ·  ");
                self.line(&values, PLAIN);
                self.line(&"╌".repeat(self.width), RULE)
            }
            return;
        }
        while widths.iter().sum::<usize>() > space {
            let Some(i) = (0..widths.len())
                .filter(|&i| widths[i] > min[i])
                .max_by_key(|&i| {
                    widths[i]
                        + if headers[i] == "WHERE" && widths[i] > 15 {
                            9
                        } else {
                            0
                        }
                })
            else {
                break;
            };
            widths[i] -= 1;
        }

        let free_col = headers.iter().position(|h| *h == "FREE");
        let device_state = headers.starts_with(&["ID", "MODEL", "STATE"]);
        let head = headers.iter().map(|s| s.to_string()).collect();
        for (i, row) in std::iter::once(head).chain(rows).enumerate() {
            let parts: Vec<_> = row.iter().zip(&widths).map(|(v, w)| split(v, *w)).collect();
            if i == 1 {
                self.line(&"─".repeat(self.width), RULE);
            }
            let available = free_col.is_some_and(|j| row[j].parse::<u64>().is_ok_and(|n| n > 0))
                || (device_state && row[2] == "idle?");
            let mine = row[0].starts_with('★');
            for n in 0..parts.iter().map(Vec::len).max().unwrap_or(0) {
                for (j, lines) in parts.iter().enumerate() {
                    let value = lines.get(n).copied().unwrap_or("");
                    let key = headers[j];
                    let right = (headers[0] == "USER" && j > 0)
                        || matches!(
                            key,
                            "FREE"
                                | "CPU"
                                | "GPU"
                                | "USED"
                                | "MAX"
                                | "TOTAL"
                                | "MINE"
                                | "OTHER"
                                | "OFF"
                                | "RUN"
                                | "PD"
                                | "UTIL"
                                | "VRAM MiB"
                                | "ID"
                                | "TIME"
                                | "PRIO"
                        );
                    if j > 0 {
                        self.output.push_str(&" ".repeat(gap))
                    }
                    let pad = widths[j].saturating_sub(value.width());
                    if i > 0 && key == "FREE" && available && !value.is_empty() {
                        self.paint(&format!("{}{value}", " ".repeat(pad)), BADGE);
                        continue;
                    }
                    if right {
                        self.output.push_str(&" ".repeat(pad))
                    }
                    let style = if i == 0 {
                        if key == "FREE" { GOOD } else { HEAD }
                    } else if key == "ARCH" && value != "?" {
                        ARCH
                    } else if (key == "MODEL" || is_model && j == 0)
                        && (free_col.is_some() || device_state)
                        && value != "-"
                    {
                        if available { MODEL_FREE } else { MODEL_BUSY }
                    } else if is_model && key == "WHERE" && !available {
                        DIM
                    } else if is_model && key == "MAX" && available {
                        AVAILABLE
                    } else if row[0] == "Total" {
                        HEAD
                    } else if mine || (key == "MINE" && value != "0") {
                        MINE
                    } else if matches!(
                        value,
                        "FAILED" | "DEGRADED" | "UNKNOWN" | "down" | "draining" | "drained"
                    ) {
                        BAD
                    } else if value.contains("drain") || value.contains("STALE") {
                        WARN
                    } else if value == "idle?" {
                        AVAILABLE
                    } else if matches!(value, "OK" | "R") {
                        GOOD
                    } else if matches!(value, "PD" | "compute") || (key == "OFF" && value != "0") {
                        WARN
                    } else if value == "·" || value == "-" || value == "0" {
                        DIM
                    } else {
                        PLAIN
                    };
                    if i > 0 && bar(key) {
                        self.paint_meter(value, key == "LOAD" && free_col.is_some() && !available);
                    } else {
                        self.paint(value, style);
                    }
                    if !right && j + 1 < widths.len() {
                        self.output.push_str(&" ".repeat(pad))
                    }
                }
                self.output.push('\n');
            }
        }
    }
    pub fn host(&mut self, name: &str, rows: &[Row], args: &Cli) {
        let Some(first) = rows.first() else {
            self.title(
                name,
                if args.jobs {
                    "No active jobs"
                } else {
                    "No matches"
                },
            );
            return;
        };
        match first {
            Row::Hardware(_) => unreachable!("grouped by model"),
            Row::Slurm { .. } => self.slurm(name, rows, args),
            Row::Ownership { .. } => self.ownership(name, rows, args.qos),
            Row::User { .. } => self.users(name, rows),
            Row::Job { .. } => self.jobs(name, rows),
            Row::Workstation { .. } => self.devices(name, rows, false),
            Row::Observation { .. } => {
                self.title(name, "Live telemetry · Slurm allocation unknown");
                for row in rows {
                    if let Row::Observation {
                        node,
                        devices,
                        error,
                        ..
                    } = row
                    {
                        if let Some(e) = error {
                            self.line(&format!("{node}  UNKNOWN  {e}"), BAD)
                        } else if devices.is_empty() {
                            self.line(&format!("{node}  No matches"), DIM)
                        } else {
                            self.devices(node, devices, true)
                        }
                    }
                }
            }
            Row::Health { .. } => {
                let cells = first.cells();
                self.line(
                    &format!(
                        "▎{name}  {}   {}   Slurm {}   GPU {}   storage {}   last OK {}",
                        cells[5], cells[0], cells[1], cells[2], cells[3], cells[4]
                    ),
                    if cells[5] == "OK" { GOOD } else { BAD },
                );
            }
            Row::Limit { .. } => {
                self.title(name, "Limits  ·  * default QoS");
                let mut last = String::new();
                for row in rows {
                    let c = row.cells();
                    if c[0] != last {
                        self.line(&format!("  {}", c[0]), MINE);
                        last = c[0].clone()
                    }
                    let mut s = format!("  {:<8} {:<10} GPU {}  Run {}", c[1], c[2], c[4], c[5]);
                    for (i, key) in [
                        (3, "Partition"),
                        (6, "Submit"),
                        (7, "Used"),
                        (8, "Resources"),
                        (9, "Per job"),
                        (10, "QoS"),
                    ] {
                        if c[i] != "-" {
                            s.push_str(&format!("  ·  {key} {}", c[i]))
                        }
                    }
                    self.line(&s, PLAIN);
                }
            }
        }
    }
    fn slurm(&mut self, name: &str, rows: &[Row], args: &Cli) {
        let (mut busy, mut total, mut free, mut cpu, mut cores) = (0, 0, 0, 0, 0);
        let show_cpu = self.width >= 60
            && rows
                .iter()
                .any(|r| matches!(r, Row::Slurm { cpu_total, .. } if *cpu_total > 0));
        let wide = self.width >= 90;
        let mut body = vec![];
        let mut prev = "";
        for (i, row) in rows.iter().enumerate() {
            let Row::Slurm {
                partition,
                node,
                gpus,
                cpu_allocated,
                cpu_total,
                flags,
            } = row
            else {
                continue;
            };
            cpu += cpu_allocated;
            cores += cpu_total;
            let mut label = partition.clone();
            if let Some(n) = node {
                let branch = if matches!(rows.get(i+1),Some(Row::Slurm{partition:p,..}) if p==partition)
                {
                    "├"
                } else {
                    "└"
                };
                let p = if partition == prev && self.width >= 48 {
                    ""
                } else {
                    partition
                };
                label = format!("{p:<9} {branch}─ {n}");
                prev = partition;
            }
            let mut add = |model: &str, used: u64, size: u64, avail: u64, note: String| {
                busy += used;
                total += size;
                free += avail;
                let mut cells = vec![std::mem::take(&mut label), model.to_owned()];
                let first = !cells[0].is_empty();
                if !first && self.width < 48 {
                    cells[0] = if let Some(n) = node {
                        format!("{partition}/{n}")
                    } else {
                        partition.clone()
                    };
                }
                if self.width >= 68 {
                    cells.push(meter(
                        used,
                        size,
                        size - used - avail,
                        if wide { 10 } else { 6 },
                    ))
                }
                cells.push(if size == 0 {
                    "-".into()
                } else {
                    format!("{used}/{size}")
                });
                cells.push(if size == 0 {
                    "-".into()
                } else {
                    avail.to_string()
                });
                if show_cpu {
                    cells.push(if first && *cpu_total > 0 {
                        format!("{cpu_allocated}/{cpu_total}")
                    } else {
                        String::new()
                    })
                }
                if wide && show_cpu {
                    cells.push(if first && *cpu_total > 0 {
                        meter(*cpu_allocated, *cpu_total, 0, 8)
                    } else {
                        String::new()
                    })
                }
                cells.push(note);
                body.push(cells)
            };
            if gpus.is_empty() {
                add("-", 0, 0, 0, flags.join(" "))
            }
            for (model, a) in gpus {
                let mut notes = flags.clone();
                if node.is_none() {
                    notes.extend(a.by_node.iter().map(|(n, k)| format!("{n}×{k}")))
                }
                add(model, a.allocated, a.total, a.free, notes.join(" "));
            }
        }
        let blocked = total - busy - free;
        let scope = if args.last_known {
            "STALE · "
        } else if args.free || args.gpu.is_some() || args.count.is_some() {
            "Filtered · "
        } else {
            ""
        };
        let mut summary = format!(
            "{scope}GPU {busy}/{total}  {}  {free} free",
            meter(busy, total, blocked, 12)
        );
        if self.width < 60 {
            summary = format!("{scope}GPU {busy}/{total}  {free} free");
        }
        if blocked > 0 {
            summary.push_str(&format!("  {blocked} blocked"))
        }
        if wide && show_cpu {
            summary.push_str(&format!("   CPU {cpu}/{cores}"))
        }
        self.title(name, &summary);
        let mut headers = vec![
            if args.nodes {
                "PARTITION / NODE"
            } else {
                "PARTITION"
            },
            "MODEL",
        ];
        if self.width >= 68 {
            headers.push("LOAD")
        }
        headers.extend(["USED", "FREE"]);
        if show_cpu {
            headers.push("CPU")
        }
        if wide && show_cpu {
            headers.push("CPU USE")
        }
        headers.push(if args.nodes {
            "STATE"
        } else {
            "FREE ON / FLAGS"
        });
        self.grid(&headers, body)
    }

    fn ownership(&mut self, name: &str, rows: &[Row], qos: bool) {
        let mut body = vec![];
        let (mut owned, mut available, mut off) = (0, 0, 0);
        for row in rows {
            let Row::Ownership {
                mine,
                free,
                blocked,
                ..
            } = row
            else {
                continue;
            };
            owned += mine;
            available += free;
            off += blocked;
            let mut cells = row.cells();
            if !qos {
                cells.pop();
            }
            body.push(cells);
        }
        self.title(
            name,
            &format!("{owned} mine   {available} free   {off} blocked"),
        );
        let mut headers = vec![
            "PARTITION",
            "MODEL",
            "FREE",
            "MINE",
            "OTHER",
            "OFF",
            "TOTAL",
        ];
        if qos {
            headers.push("QOS · GPU")
        }
        self.grid(&headers, body)
    }

    fn users(&mut self, name: &str, rows: &[Row]) {
        let mut nodes = BTreeSet::new();
        let (mut busy, mut owned, mut pending) = (0, 0, 0);
        for r in rows {
            if let Row::User {
                by_node,
                gpus,
                mine,
                pending: p,
                ..
            } = r
            {
                nodes.extend(by_node.keys().map(String::as_str));
                busy += gpus;
                pending += p;
                if *mine {
                    owned += gpus
                }
            }
        }
        self.title(
            name,
            &format!("{busy} GPUs   {owned} mine   {pending} pending   ★ yours"),
        );
        let nodes: Vec<_> = nodes.into_iter().collect();
        let col = nodes
            .iter()
            .map(|n| n.width() + 2)
            .max()
            .unwrap_or(6)
            .max(5);
        let gap = if self.width < 72 { 1 } else { 2 };
        let mut base = [5, 3, 2, 3, 3];
        let mut sums = [0u64; 4];
        for r in rows {
            if let Row::User {
                user,
                mine,
                jobs,
                pending,
                cpus,
                gpus,
                ..
            } = r
            {
                base[0] = base[0].max(user.width() + if *mine { 2 } else { 0 });
                for (s, v) in sums.iter_mut().zip([jobs, pending, cpus, gpus]) {
                    *s += v;
                }
            }
        }
        for (w, n) in base[1..].iter_mut().zip(sums) {
            *w = (*w).max(n.to_string().len());
        }
        let page_size = (self
            .width
            .saturating_sub(base.iter().sum::<usize>() + 4 * gap)
            / (col - 2 + gap))
            .max(1);
        let pages = nodes.len().div_ceil(page_size).max(1);
        for i in 0..pages {
            let page = &nodes[i * page_size..nodes.len().min((i + 1) * page_size)];
            if pages > 1 {
                self.line(&format!("  GPU by node  {}/{}", i + 1, pages), DIM)
            }
            let mut headers = vec!["USER", "RUN", "PD", "CPU", "GPU"];
            headers.extend(page);
            let mut body = vec![];
            let mut totals = vec![0; page.len()];
            for r in rows {
                let Row::User { by_node, mine, .. } = r else {
                    continue;
                };
                let mut cells = r.cells();
                if *mine {
                    cells[0].insert_str(0, "★ ")
                }
                for (sum, n) in totals.iter_mut().zip(page) {
                    *sum += by_node.get(*n).copied().unwrap_or(0);
                    cells.push(by_node.get(*n).map_or("·".into(), u64::to_string));
                }
                body.push(cells)
            }
            let mut total = vec!["Total".to_owned()];
            total.extend(sums.into_iter().chain(totals).map(|n| n.to_string()));
            body.push(total);
            self.grid(&headers, body)
        }
    }

    fn jobs(&mut self, name: &str, rows: &[Row]) {
        self.title(
            name,
            &format!(
                "{} {}",
                rows.len(),
                if rows.len() == 1 { "job" } else { "jobs" }
            ),
        );
        for (label, states, style) in [
            ("Running", "R", GOOD),
            ("Pending", "PD", WARN),
            ("Other", "", DIM),
        ] {
            let mut body = vec![];
            for row in rows {
                let Row::Job { state, details, .. } = row else {
                    continue;
                };
                if state != states && !(states.is_empty() && state != "R" && state != "PD") {
                    continue;
                }
                let c = row.cells();
                let indices = if self.width >= 108 {
                    vec![3, 8, 0, 1, 4, 2, 5, 6, 7]
                } else {
                    vec![3, 8, 0, 4, 2, 5, 6, 7]
                };
                let mut cells: Vec<_> = indices.iter().map(|&j| c[j].clone()).collect();
                if self.width >= 100 {
                    cells.extend_from_slice(details);
                }
                body.push(cells);
            }
            if body.is_empty() {
                continue;
            }
            self.line(&format!("  {label}  ·  {}", body.len()), style);
            let mut headers = vec![
                "JOBID",
                "NAME",
                "USER",
                "PART",
                "QOS",
                "ST",
                "TIME",
                "NODE / REASON",
            ];
            if self.width >= 108 {
                headers.insert(3, "ACCOUNT")
            }
            if self.width >= 100 {
                headers.extend(["CPU", "GRES", "PRIO"])
            }
            self.grid(&headers, body)
        }
    }

    fn devices(&mut self, name: &str, rows: &[Row], nested: bool) {
        let idle = rows
            .iter()
            .filter(|r| matches!(r,Row::Workstation{state,..} if state=="idle?"))
            .count();
        let summary = format!("{idle}/{} possibly idle", rows.len());
        if nested {
            self.line(&format!("  {name}   {summary}"), HEAD)
        } else {
            self.title(name, &summary)
        }
        let mut headers = vec!["ID", "MODEL", "STATE", "VRAM MiB"];
        if self.width >= 76 {
            headers.push("VRAM USE")
        }
        headers.push("UTIL");
        if self.width >= 62 {
            headers.push("GPU USE")
        }
        let mut body = vec![];
        for r in rows {
            let Row::Workstation {
                used_mib,
                total_mib,
                util_pct,
                ..
            } = r
            else {
                continue;
            };
            let mut cells = r.cells();
            if self.width >= 76 {
                cells.insert(4, meter(*used_mib, *total_mib, 0, 10))
            }
            if self.width >= 62 {
                cells.push(meter(*util_pct, 100, 0, 10))
            }
            body.push(cells)
        }
        self.grid(&headers, body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy;
    fn draw(args: &Cli, rows: &[Row]) -> String {
        let mut screen = Screen::new(args);
        screen.color = Depth::Off;
        screen.host("example", rows, args);
        screen.output
    }
    #[test]
    fn disjoint_capacity() {
        assert_eq!(meter(2, 4, 1, 4), "██×░");
        assert_eq!(meter(0, 0, 0, 4), "");
    }
    #[test]
    fn model_contrast_keeps_free_badge() {
        let mut screen = Screen {
            width: 100,
            color: Depth::Rgb,
            theme: Theme::Dark,
            output: String::new(),
        };
        screen.grid(
            &["MODEL", "ARCH", "FREE"],
            vec![
                vec!["NVIDIA A".into(), "Test".into(), "0".into()],
                vec!["NVIDIA B".into(), "Test".into(), "1".into()],
            ],
        );
        assert!(screen.output.contains("\x1b[38;2;116;123;136mA"));
        assert!(screen.output.contains("\x1b[38;2;255;255;255mB"));
        assert!(screen.output.contains("\x1b[7;38;2;113;239;173m   1"));
    }
    #[test]
    fn model_load_and_width() {
        assert_eq!(meter(1, 1000, 1, 6), "█×░░░░");
        assert_eq!(meter(999, 1000, 0, 6), "█████░");
        for width in [32, 60, 80, 100, 120] {
            let mut screen = Screen {
                width,
                color: Depth::Off,
                theme: Theme::Dark,
                output: String::new(),
            };
            screen.title("GPU  ·  Slurm", "1/8 cards free   2 off   62% used");
            screen.grid(
                &["MODEL", "ARCH", "LOAD", "FREE", "WHERE"],
                vec![vec![
                    "NVIDIA Test GPU".into(),
                    "Test".into(),
                    meter(5, 8, 2, 8),
                    "1".into(),
                    "host×1".into(),
                ]],
            );
            assert!(screen.output.lines().all(|l| l.width() <= width));
            assert!(screen.output.contains("NVIDIA"));
            assert!(screen.output.contains("█████××░"));
            assert!(!screen.output.contains('\x1b'));
        }
    }
    #[test]
    fn narrow_and_wide() {
        for width in [32, 40, 48, 60, 68, 72, 80, 90, 100, 120, 160] {
            let args = Cli {
                width: Some(width),
                nodes: true,
                ..Default::default()
            };
            let rows = crate::query::slurm(
                "node01 gpu up draining 8/0/0/8 gpu:accelerator:4 gpu:accelerator:2",
                &[],
                &args,
            )
            .unwrap();
            let out = draw(&args, &rows);
            assert!(
                out.lines().all(|l| l.width() <= width as usize),
                "{width}: {out}"
            );
            assert!(
                out.split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .contains("2 blocked"),
                "{out}"
            );
            assert!(!out.contains('\x1b'));
        }
    }
    #[test]
    fn matrix_marks_owners_and_counts_multi_node_jobs_once() {
        let args = Cli {
            users: true,
            width: Some(100),
            ..Default::default()
        };
        let data = "alice\nUserId=alice JobState=RUNNING NumCPUs=8 AllocTRES=gres/gpu=4 NodeList=n[1-2]\nUserId=bob JobState=RUNNING NumCPUs=2 AllocTRES=gres/gpu=1 NodeList=n3";
        let rows = policy::parse(data, &[], &args).unwrap();
        let out = draw(&args, &rows);
        assert!(
            out.contains("★ alice")
                && out.contains("multi")
                && out.contains("5 GPUs")
                && out.contains("Total")
        );
        assert!(!serde_json::to_string(&rows).unwrap().contains("by_node"));
    }
    #[test]
    fn job_details_are_visual_only() {
        let args = Cli {
            jobs: true,
            width: Some(120),
            ..Default::default()
        };
        let rows = policy::parse(
            "alice\n4|gres/gpu:a:1|12345|alice|lab|high|10|batch|PD|0:00|(Resources)|계산|test",
            &[],
            &args,
        )
        .unwrap();
        let out = draw(&args, &rows);
        for token in ["Pending", "12345", "gpu:a:1", "계산|test"] {
            assert!(out.contains(token));
        }
        assert!(!serde_json::to_string(&rows).unwrap().contains("details"));
    }
}
