use serde_json::Value;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    process::{Command, Output},
};
use tempfile::TempDir;

struct Fixture(TempDir);
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("config.toml"),
            r#"
[defaults]
timeout = 4
ssh_persist = 21
[slow]
kind = "slurm"
timeout = 1
[fast]
kind = "slurm"
[broken]
kind = "slurm"
ssh_multiplex = false
"#,
        )
        .unwrap();
        let script = dir.path().join("ssh");
        fs::write(
            &script,
            r#"#!/bin/sh
echo "$*" >> calls
while [ "$1" != "--" ]; do shift; done
case "$2" in
slow) sleep 3;;
later) sleep 0.2;;
broken) exit 7;;
esac
exec sh -c "$3"
"#,
        )
        .unwrap();
        fs::set_permissions(script, fs::Permissions::from_mode(0o700)).unwrap();
        let sinfo = dir.path().join("sinfo");
        fs::write(
            &sinfo,
            "#!/bin/sh\necho 'node    part up    mixed 2/2/0/4 gpu:a:2 gpu:a:1'\n",
        )
        .unwrap();
        fs::set_permissions(sinfo, fs::Permissions::from_mode(0o700)).unwrap();
        Self(dir)
    }
    fn run(&self, args: &[&str]) -> Output {
        let dir = self.0.path();
        Command::new(env!("CARGO_BIN_EXE_vq"))
            .current_dir(dir)
            .env("XDG_CACHE_HOME", dir)
            .env("XDG_RUNTIME_DIR", dir)
            .env("PATH", format!("{}:/usr/bin:/bin", dir.display()))
            .args(["--config", "config.toml"])
            .args(args)
            .output()
            .unwrap()
    }
    fn calls(&self) -> String {
        fs::read_to_string(self.0.path().join("calls")).unwrap()
    }
}
#[test]
fn cache_reuses_raw_snapshot_and_refreshes() {
    let f = Fixture::new();
    for args in [
        &["--cache-ttl", "60", "fast"][..],
        &["--cache-ttl", "60", "--refresh", "fast"],
    ] {
        let out = f.run(args);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let hit = f.run(&["--cache-ttl", "60", "--json", "--timing", "-c", "2", "fast"]);
        assert!(String::from_utf8_lossy(&hit.stderr).contains("cache"));
        let json: Value = serde_json::from_slice(&hit.stdout).unwrap();
        assert_eq!(json["hosts"]["fast"], serde_json::json!([]));
    }
    assert_eq!(f.calls().matches("ControlPersist=21").count(), 2);
    assert!(f.run(&["fast", "--no-mux"]).status.success());
    assert_eq!(f.calls().matches("ControlMaster=auto").count(), 2);
    assert_eq!(f.calls().matches("sinfo -Nh").count(), 3);
}
#[test]
fn timeouts_and_failures_keep_other_hosts() {
    let f = Fixture::new();
    let out = f.run(&["--json", "--timing"]);
    assert_eq!(out.status.code(), Some(1));
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        json["errors"]["slow"]
            .as_str()
            .unwrap()
            .contains("after 1s")
    );
    assert!(json["errors"]["broken"].is_string());
    assert_eq!(json["hosts"]["fast"][0]["gpus"]["a"]["free"], 1);
    assert!(String::from_utf8_lossy(&out.stderr).contains("total"));
    assert!(
        !f.calls()
            .lines()
            .find(|s| s.contains("-- broken"))
            .unwrap()
            .contains("ControlMaster")
    );
}
#[test]
fn stream_displays_fast_host_before_timeout() {
    let f = Fixture::new();
    let out = f.run(&["slow", "fast", "--stream"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stdout).contains("fast"));
    assert!(String::from_utf8_lossy(&out.stderr).contains("slow"));
    assert_eq!(f.run(&["--stream", "--json"]).status.code(), Some(2));
}
#[test]
fn compact_user_query_and_failed_command() {
    let f = Fixture::new();
    let script = f.0.path().join("scontrol");
    fs::write(&script,"#!/bin/sh\necho 'JobId=1 UserId=test(1) JobState=RUNNING NumCPUs=8 AllocTRES=cpu=8,gres/gpu=2 Extra=noise'\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let out = f.run(&["fast", "-u", "--json"]);
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["hosts"]["fast"][0]["gpus"], 2);
    fs::write(&script, "#!/bin/sh\nexit 42\n").unwrap();
    assert!(!f.run(&["fast", "-u"]).status.success());
}

#[test]
fn stream_reorders_completed_queries() {
    let f = Fixture::new();
    let path = f.0.path().join("config.toml");
    fs::write(&path, "[later]\nkind='slurm'\n[fast]\nkind='slurm'").unwrap();
    for (flags, first) in [(&["--stream"][..], "fast"), (&[][..], "later")] {
        let output = f.run(flags);
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.lines().nth(1).unwrap().starts_with(first));
    }
}

#[test]
fn fallback_preserves_partial_results_and_keeps_history_separate() {
    let f = Fixture::new();
    let dir = f.0.path();
    fs::write(
        dir.join("config.toml"),
        r#"
[cluster]
kind="slurm"
fallback_via="bridge"
fallback_nodes={n1="working",n2="bad"}
"#,
    )
    .unwrap();
    fs::write(
        dir.join("ssh"),
        r#"#!/bin/sh
while [ "$1" != "--" ]; do shift; done
case "$2" in
bridge) case "$3" in
  *working*) echo '0, A, RTX, 1, 24000, 0'; echo ---apps---;;
  *) exit 8;;
esac;;
cluster) exec sh -c "$3";;
esac
"#,
    )
    .unwrap();
    assert!(f.run(&["cluster"]).status.success());
    fs::write(dir.join("sinfo"), "#!/bin/sh\nexit 9\n").unwrap();
    let out = f.run(&["--json", "cluster"]);
    assert_eq!(out.status.code(), Some(1));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let rows = &report["hosts"]["cluster"];
    assert_eq!(rows[0]["kind"], "observation");
    assert_eq!(rows[0]["devices"][0]["state"], "idle?");
    assert!(rows[0]["slurm_error"].is_string());
    assert!(rows[1]["error"].is_string());
    assert!(rows[1]["devices"].as_array().unwrap().is_empty());
    let offline = f.run(&["--last-known", "cluster"]);
    assert!(offline.status.success());
    assert!(String::from_utf8_lossy(&offline.stdout).contains("STALE("));
    assert_eq!(f.run(&["--direct", "--jobs"]).status.code(), Some(2));
    let direct = f.run(&["cluster", "--direct", "--json"]);
    let report: Value = serde_json::from_slice(&direct.stdout).unwrap();
    assert!(report["hosts"]["cluster"][0]["slurm_error"].is_null());
}

#[test]
fn health_reports_failed_storage_and_keeps_last_success() {
    let f = Fixture::new();
    let dir = f.0.path();
    let ping = dir.join("scontrol");
    fs::write(&ping, "#!/bin/sh\necho 'Slurmctld(primary) is UP'\n").unwrap();
    fs::set_permissions(ping, fs::Permissions::from_mode(0o700)).unwrap();
    let storage = dir.join("storage with spaces");
    fs::create_dir(&storage).unwrap();
    fs::write(
        dir.join("config.toml"),
        format!("[fast]\nkind='slurm'\nstorage_path='{}'", storage.display()),
    )
    .unwrap();
    assert!(f.run(&["--health"]).status.success());
    fs::remove_dir(storage).unwrap();
    let out = f.run(&["--health", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    let data: Value = serde_json::from_slice(&out.stdout).unwrap();
    let row = &data["hosts"]["fast"][0];
    assert_eq!(row["storage"], "FAILED");
    assert_eq!(row["slurm"], "OK");
    assert!(row["last_ok_s"].is_number());
}
#[test]
fn identities_are_read_only() {
    let f = Fixture::new();
    assert_eq!(
        f.run(&[
            "--identity",
            "demo",
            "--submit",
            "fast",
            "--cwd",
            ".",
            "--",
            "job.sh"
        ])
        .status
        .code(),
        Some(2)
    );
    assert!(
        !f.run(&["fast", "--identity", "unlisted", "-j"])
            .status
            .success()
    );
    assert!(!f.0.path().join("calls").exists());
}

#[test]
fn visual_layout_is_opt_in_for_pipes() {
    let f = Fixture::new();
    let auto = f.run(&["fast"]);
    let plain = f.run(&["fast", "--plain"]);
    assert_eq!(auto.stdout, plain.stdout);
    let pretty = f.run(&["fast", "--width", "80"]);
    let text = String::from_utf8(pretty.stdout).unwrap();
    assert!(text.contains("GPU 1/2") && text.contains("node×1"));
    assert!(!text.contains('\x1b'));
    assert!(!f.run(&["fast", "--pretty", "--json"]).status.success());
}

#[test]
fn palettes_preserve_content_and_respect_color_policy() {
    let f = Fixture::new();
    let run = |color: &str, theme: &str, depth: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_vq"))
            .current_dir(f.0.path())
            .env("PATH", format!("{}:/usr/bin:/bin", f.0.path().display()))
            .env("XDG_RUNTIME_DIR", f.0.path())
            .env("NO_COLOR", "1")
            .env("COLORTERM", depth)
            .env("TERM", "xterm-256color")
            .args([
                "--config",
                "config.toml",
                "fast",
                "--width",
                "90",
                "--color",
                color,
                "--theme",
                theme,
            ])
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let plain = run("auto", "dark", "truecolor");
    assert!(!plain.contains('\x1b'));
    assert_eq!(plain, run("never", "light", ""));
    for (theme, depth, badge) in [
        ("dark", "truecolor", "38;2;113;239;173"),
        ("light", "24bit", "38;2;0;103;64"),
        ("dark", "", "38;5;121"),
    ] {
        let output = run("always", theme, depth);
        assert!(output.contains(&format!("\x1b[1;7;{badge}m")));
        let mut pieces = output.split("\x1b[");
        let mut stripped = pieces.next().unwrap().to_owned();
        for piece in pieces {
            stripped.push_str(piece.split_once('m').unwrap().1);
        }
        assert_eq!(stripped, plain);
    }
}
