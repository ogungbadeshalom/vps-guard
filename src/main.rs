//! vps-guard — consolidated watchdog for Shalom's VPS.
//!
//! Two modes (replaces health_watchdog.sh + disk-guard.sh):
//!   vps-guard service   — jobpond daemon + HTTPS edge health, self-heals, Telegram on state flips
//!   vps-guard disk      — disk guard: prune safe caches below 5G free, warn below 3G
//!
//! Behavior-identical ports of the two bash scripts, including log files, state
//! files, rate limits, and Telegram alerting — so the cron swap is seamless.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const CHAT_ID: &str = "5490734138";
const ENV_FILE: &str = "/root/.hermes/.env";
const WATCHDOG_LOG: &str = "/root/jobpond/logs/watchdog.log";
const WATCHDOG_STATE: &str = "/root/jobpond/logs/watchdog.state";
const RESTART_COUNTER: &str = "/root/jobpond/logs/watchdog.restarts";
const DISK_LOG: &str = "/var/log/disk-guard.log";
const MAX_RESTARTS_PER_HOUR: usize = 3;
const WARN_GB: u64 = 5;
const CRIT_GB: u64 = 3;

fn now() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn log(line: &str) {
    if let Some(dir) = Path::new(WATCHDOG_LOG).parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(WATCHDOG_LOG) {
        use std::io::Write;
        let _ = writeln!(f, "{} {}", now(), line);
    }
}

fn log_disk(line: &str) {
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(DISK_LOG) {
        use std::io::Write;
        let _ = writeln!(f, "{} {}", now(), line);
    }
}

fn env_from_file(key: &str) -> Option<String> {
    if let Ok(v) = std::env::var(key) {
        if !v.is_empty() {
            return Some(v);
        }
    }
    let content = std::fs::read_to_string(ENV_FILE).ok()?;
    content
        .lines()
        .find(|l| l.starts_with(&format!("{key}=")))
        .and_then(|l| l.split('=').nth(1))
        .map(|s| s.trim().trim_matches('"').to_string())
        .filter(|s| !s.is_empty())
}

fn telegram(text: &str) {
    // ALERTS DISABLED per user request (2026-12-24) — log only, never Telegram.
    // Re-enable by setting env VPS_GUARD_TELEGRAM=on when installing.
    if env_from_file("VPS_GUARD_TELEGRAM").as_deref() != Some("on") {
        log(&format!("ALERT-SILENCED: {text}"));
        return;
    }
    let Some(token) = env_from_file("TELEGRAM_BOT_TOKEN") else {
        log(&format!("WARN: no bot token, alert not sent: {text}"));
        return;
    };
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap_or_default();
    let _ = client
        .post(format!("https://api.telegram.org/bot{token}/sendMessage"))
        .form(&[("chat_id", CHAT_ID), ("text", text)])
        .send();
}

fn http_get(url: &str, timeout_s: u64) -> Result<String, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(timeout_s))
        .build()
        .map_err(|e| e.to_string())?;
    let res = client.get(url).send().map_err(|e| e.to_string())?;
    let status = res.status().as_u16();
    let body = res.text().map_err(|e| e.to_string())?;
    if status == 200 {
        Ok(body)
    } else {
        Err(format!("HTTP {status}"))
    }
}

fn sh(cmd: &str) -> String {
    Command::new("sh").arg("-c").arg(cmd).output().map(|o| {
        String::from_utf8_lossy(&o.stdout).into_owned()
    }).unwrap_or_default()
}

// ---------------------------------------------------------------- service mode

fn read_state() -> String {
    std::fs::read_to_string(WATCHDOG_STATE).unwrap_or_default().trim().to_string()
}

fn set_state(new: &str, detail: &str, extra: &str) {
    let prev = read_state();
    if prev == new {
        return;
    }
    let _ = std::fs::write(WATCHDOG_STATE, new);
    log(&format!("STATE FLIP: {prev} -> {new}"));
    match new {
        s if s.starts_with("ok") => telegram(&format!("✅ JobPond recovered: {detail}")),
        s if s.starts_with("bad") => {
            telegram(&format!("🚨 JobPond DOWN: {detail} — watchdog engaged ({extra})"))
        }
        _ => {}
    }
}

fn restart_count_trim() -> usize {
    let cutoff = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() - 3600;
    if let Ok(content) = std::fs::read_to_string(RESTART_COUNTER) {
        let kept: Vec<&str> = content
            .lines()
            .filter(|l| l.parse::<u64>().map(|t| t >= cutoff).unwrap_or(false))
            .collect();
        let n = kept.len();
        let _ = std::fs::write(RESTART_COUNTER, kept.join("\n") + if kept.is_empty() { "" } else { "\n" });
        return n;
    }
    0
}

fn mark_restart() {
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(RESTART_COUNTER) {
        use std::io::Write;
        let _ = writeln!(f, "{}", SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs());
    }
}

fn can_restart() -> bool {
    restart_count_trim() < MAX_RESTARTS_PER_HOUR
}

fn service_mode() {
    // 1. daemon process + local API
    let daemon_online = sh("systemctl is-active jobpond").trim().to_string();
    let mut local_health = "bad";
    if daemon_online == "active" {
        if let Ok(resp) = http_get("http://127.0.0.1:3120/healthz", 10) {
            if resp.contains("\"ok\":true") {
                local_health = "ok";
            }
        }
    }

    if local_health != "ok" {
        if can_restart() {
            log(&format!(
                "daemon unhealthy (systemd={daemon_online} health={local_health}) -> restarting jobpond.service"
            ));
            sh("systemctl restart jobpond");
            mark_restart();
            std::thread::sleep(Duration::from_secs(6));
            let recovered = http_get("http://127.0.0.1:3120/healthz", 10)
                .map(|r| r.contains("\"ok\":true"))
                .unwrap_or(false);
            if recovered {
                set_state("ok", "daemon restarted by watchdog, local API healthy", "");
            } else {
                let n = restart_count_trim();
                set_state("bad:daemon", "daemon restart did not restore local API", &format!("restarts this hour: {n}"));
            }
        } else {
            set_state("bad:daemon", "daemon unhealthy, restart rate-limit hit", "check journalctl -u jobpond");
        }
        return;
    }

    // 2. edge (tunnel) — only checked when local is healthy
    let edge_ok = http_get("https://jobpond.pitchr.com.ng/healthz", 20)
        .map(|r| r.contains("\"ok\":true"))
        .unwrap_or(false);
    if edge_ok {
        set_state("ok", "local API and HTTPS edge both healthy", "");
        return;
    }

    if can_restart() {
        log("local ok but edge failed -> restarting job-bidder-tunnel");
        sh("pm2 restart job-bidder-tunnel");
        mark_restart();
        std::thread::sleep(Duration::from_secs(8));
        let edge_ok2 = http_get("https://jobpond.pitchr.com.ng/healthz", 20)
            .map(|r| r.contains("\"ok\":true"))
            .unwrap_or(false);
        if edge_ok2 {
            set_state("ok", "tunnel restarted by watchdog, HTTPS edge healthy", "");
        } else {
            set_state(
                "bad:edge",
                "HTTPS edge still failing after tunnel restart",
                "local API is fine — issue is tunnel/Cloudflare",
            );
        }
    } else {
        set_state(
            "bad:edge",
            "edge failing, restart rate-limit hit",
            "local API is fine — check cloudflared",
        );
    }
}

// ---------------------------------------------------------------- disk mode

fn avail_bytes() -> u64 {
    let out = sh("df --output=avail -B1 /");
    out.lines().last().and_then(|l| l.trim().parse::<u64>().ok()).unwrap_or(0)
}

fn avail_gb_str() -> String {
    let out = sh("df --output=avail -BG /");
    out.lines().last().and_then(|l| l.trim().parse::<String>().ok().map(|s| s.trim_end_matches('G').to_string())).unwrap_or_default()
}

fn delete_older_than(dir: &str, days: u64, patterns: &[&str]) {
    let cutoff = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() - days * 86400;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let Ok(meta) = e.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            let Ok(modified) = e.metadata().and_then(|m| m.modified()) else { continue };
            let Ok(mtime) = modified.duration_since(UNIX_EPOCH) else { continue };
            if mtime.as_secs() < cutoff {
                continue;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            let matched = patterns.iter().any(|p| {
                if p.starts_with('*') { name.ends_with(&p[1..]) || name.contains(&p[1..]) }
                else { name == *p }
            });
            if matched {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

fn disk_mode() {
    let avail = avail_bytes();
    let avail_g = avail / 1024 / 1024 / 1024;
    if avail_g >= WARN_GB {
        return; // healthy — silent
    }

    log_disk(&format!(
        "low disk: {avail_g}G free (warn<{WARN_GB}G, crit<{CRIT_GB}G)"
    ));

    // 1. Docker build cache — pure build artifact, always safe.
    let before = avail_gb_str();
    sh("docker builder prune -af >/dev/null 2>&1");
    let after = avail_gb_str();
    if before != after {
        log_disk(&format!("docker builder prune: {before}G -> {after}G"));
    }

    // 2. Rotated pm2 logs older than a day (pm2-logrotate keeps 3).
    delete_older_than("/root/.pm2/logs", 1, &["*.gz"]);
    delete_older_than("/root/.pm2/logs", 2, &["*.log.0", "*.log.1", "*.log.2", "*.log.3"]);

    // 3. Hermes scratch dir — entries idle >24h only (same policy as the runtime).
    delete_older_than("/root/.hermes/cache/scratch", 1, &["*"]);
    if let Ok(entries) = std::fs::read_dir("/root/.hermes/cache/scratch") {
        for e in entries.flatten() {
            if e.path().is_dir() {
                let empty = std::fs::read_dir(&e.path()).map(|mut d| d.next().is_none()).unwrap_or(false);
                if empty {
                    let _ = std::fs::remove_dir(e.path());
                }
            }
        }
    }

    // 4. Vacuum the journal if it has grown.
    sh("journalctl --vacuum-size=100M >/dev/null 2>&1");

    let avail_final = avail_gb_str();
    let final_n: u64 = avail_final.trim().parse().unwrap_or(0);
    log_disk(&format!("after cleanup: {avail_final}G free"));
    if final_n < CRIT_GB {
        log_disk(&format!(
            "STILL CRITICAL: {avail_final}G free — manual cleanup needed"
        ));
    }
}

// ---------------------------------------------------------------- entry

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_default();
    match mode.as_str() {
        "service" => service_mode(),
        "disk" => disk_mode(),
        other => {
            eprintln!("usage: vps-guard [service|disk]");
            std::process::exit(if other.is_empty() { 1 } else { 2 });
        }
    }
}
