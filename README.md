# vps-guard

Consolidated VPS watchdog for Shalom's box — one Rust binary replacing
`health_watchdog.sh` + `disk-guard.sh`. Behavior-identical ports, same log
files, state files, rate limits. Telegram alerts silenced per user request
(re-enable with `VPS_GUARD_TELEGRAM=on` in the cron/env).

## Modes

- `vps-guard service` — jobpond daemon + HTTPS edge health. Self-heals
  (systemctl restart / pm2 tunnel restart), rate-limited to 3 restarts/hour,
  Telegram on ok<->bad state flips (currently silenced).
- `vps-guard disk` — disk guard: below 5G free prunes SAFE caches only
  (docker build cache, rotated pm2 logs, hermes scratch >24h idle, journal
  vacuum). Below 3G logs STILL CRITICAL. Never touches user data.

## Install

```
cp target/release/vps-guard /usr/local/bin/
# cron:
*/2  * * * * /usr/local/bin/vps-guard service >/dev/null 2>&1
*/10 * * * * /usr/local/bin/vps-guard disk   >/dev/null 2>&1
```

Logs: `/root/jobpond/logs/watchdog.log` (service), `/var/log/disk-guard.log` (disk).
State: `/root/jobpond/logs/watchdog.state` (`ok` / `bad:daemon` / `bad:edge`).
