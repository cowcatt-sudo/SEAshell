use std::collections::HashMap;
use std::time::Instant;

use anyhow::{anyhow, Result};
use serde::Serialize;

pub const MONITOR_SAMPLE_CMD: &str = "cat /proc/loadavg; echo ---; head -1 /proc/stat; echo ---; cat /proc/meminfo; echo ---; cat /proc/net/dev; echo ---; df -P -B1 2>/dev/null; echo ---; cat /proc/uptime; echo ---; ps -eo rss,pcpu,comm,args --sort=-rss 2>/dev/null | head -15; echo ---; ps -eo rss,pcpu,comm,args --sort=-pcpu 2>/dev/null | head -15; echo ---; ip -4 route get 1.1.1.1 2>/dev/null | head -1";

pub const MONITOR_STATIC_CMD: &str = "grep PRETTY_NAME /etc/os-release 2>/dev/null; echo ---; uname -r; echo ---; hostname; echo ---; nproc; echo ---; head -1 /proc/meminfo; echo ---; uname -s; echo ---; uname -m; echo ---; grep -m1 'model name' /proc/cpuinfo; grep -m1 'cpu MHz' /proc/cpuinfo; grep -m1 'cache size' /proc/cpuinfo; grep -m1 'bogomips' /proc/cpuinfo";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MonitorStatic {
    pub os_name: String,
    pub kernel_name: String,
    pub kernel: String,
    pub arch: String,
    pub hostname: String,
    pub cpu_cores: u32,
    pub cpu_model: String,
    pub cpu_mhz: String,
    pub cpu_cache: String,
    pub cpu_bogomips: String,
    pub mem_total_kb: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CpuBreakdown {
    pub user: f64,
    pub system: f64,
    pub nice: f64,
    pub idle: f64,
    pub iowait: f64,
    pub irq: f64,
    pub softirq: f64,
    pub steal: f64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProcessStat {
    pub rss_kb: u64,
    pub cpu_pct: f64,
    pub command: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DiskMountStat {
    pub filesystem: String,
    pub mount: String,
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub avail_bytes: u64,
    pub used_pct: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RawNetStat {
    pub iface: String,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RawSample {
    pub load_avg: [f64; 3],
    /// [user, nice, system, idle, iowait, irq, softirq, steal]
    pub cpu_fields: [u64; 8],
    pub mem_total_kb: u64,
    pub mem_used_kb: u64,
    pub swap_total_kb: u64,
    pub swap_used_kb: u64,
    pub net_raw: Vec<RawNetStat>,
    pub disks: Vec<DiskMountStat>,
    pub uptime_secs: u64,
    pub top_by_mem: Vec<ProcessStat>,
    pub top_by_cpu: Vec<ProcessStat>,
    pub default_iface: String,
    pub route_src_ip: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NetIfaceRate {
    pub iface: String,
    pub rx_bps: f64,
    pub tx_bps: f64,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MonitorSample {
    pub timestamp_ms: u64,
    pub load_avg: [f64; 3],
    pub cpu_pct: Option<f64>,
    pub cpu_breakdown: Option<CpuBreakdown>,
    pub mem_total_kb: u64,
    pub mem_used_kb: u64,
    pub swap_total_kb: u64,
    pub swap_used_kb: u64,
    pub uptime_secs: u64,
    pub top_by_mem: Vec<ProcessStat>,
    pub top_by_cpu: Vec<ProcessStat>,
    pub default_iface: String,
    pub route_src_ip: String,
    pub interfaces: Vec<NetIfaceRate>,
    pub disks: Vec<DiskMountStat>,
}

/// Per-connection stateful delta tracker for CPU%, 8-field CPU breakdown, and NIC rx/tx bytes/sec.
#[derive(Default)]
pub struct MonitorDeltaState {
    prev_cpu: Option<[u64; 8]>,
    prev_net: Option<(Instant, HashMap<String, (u64, u64)>)>,
}

impl MonitorDeltaState {
    pub fn compute(&mut self, raw: RawSample, now: Instant, timestamp_ms: u64) -> MonitorSample {
        let (cpu_pct, cpu_breakdown) = if let Some(prev) = self.prev_cpu {
            let mut d = [0u64; 8];
            let mut d_total = 0u64;
            for i in 0..8 {
                d[i] = raw.cpu_fields[i].saturating_sub(prev[i]);
                d_total = d_total.saturating_add(d[i]);
            }
            if d_total > 0 {
                let f = |v: u64| ((v as f64 / d_total as f64) * 100.0 * 10.0).round() / 10.0;
                let idle_all = d[3].saturating_add(d[4]);
                let busy = d_total.saturating_sub(idle_all) as f64;
                let total_pct = ((busy / d_total as f64) * 100.0).clamp(0.0, 100.0);
                let bd = CpuBreakdown {
                    user: f(d[0]),
                    nice: f(d[1]),
                    system: f(d[2]),
                    idle: f(d[3]),
                    iowait: f(d[4]),
                    irq: f(d[5]),
                    softirq: f(d[6]),
                    steal: f(d[7]),
                };
                (Some(total_pct), Some(bd))
            } else {
                (
                    Some(0.0),
                    Some(CpuBreakdown {
                        user: 0.0,
                        system: 0.0,
                        nice: 0.0,
                        idle: 100.0,
                        iowait: 0.0,
                        irq: 0.0,
                        softirq: 0.0,
                        steal: 0.0,
                    }),
                )
            }
        } else {
            (None, None)
        };
        self.prev_cpu = Some(raw.cpu_fields);

        let mut next_net_map = HashMap::with_capacity(raw.net_raw.len());
        let mut interfaces = Vec::with_capacity(raw.net_raw.len());

        let elapsed_secs = self
            .prev_net
            .as_ref()
            .map(|(t, _)| now.saturating_duration_since(*t).as_secs_f64())
            .unwrap_or(0.0);

        for n in raw.net_raw {
            let (rx_bps, tx_bps) = if elapsed_secs > 0.05 {
                if let Some((_, prev_map)) = &self.prev_net {
                    if let Some((prev_rx, prev_tx)) = prev_map.get(&n.iface) {
                        let drx = n.rx_bytes.saturating_sub(*prev_rx) as f64 / elapsed_secs;
                        let dtx = n.tx_bytes.saturating_sub(*prev_tx) as f64 / elapsed_secs;
                        (drx, dtx)
                    } else {
                        (0.0, 0.0)
                    }
                } else {
                    (0.0, 0.0)
                }
            } else {
                (0.0, 0.0)
            };

            next_net_map.insert(n.iface.clone(), (n.rx_bytes, n.tx_bytes));
            interfaces.push(NetIfaceRate {
                iface: n.iface,
                rx_bps,
                tx_bps,
                rx_bytes: n.rx_bytes,
                tx_bytes: n.tx_bytes,
            });
        }
        self.prev_net = Some((now, next_net_map));

        MonitorSample {
            timestamp_ms,
            load_avg: raw.load_avg,
            cpu_pct,
            cpu_breakdown,
            mem_total_kb: raw.mem_total_kb,
            mem_used_kb: raw.mem_used_kb,
            swap_total_kb: raw.swap_total_kb,
            swap_used_kb: raw.swap_used_kb,
            uptime_secs: raw.uptime_secs,
            top_by_mem: raw.top_by_mem,
            top_by_cpu: raw.top_by_cpu,
            default_iface: raw.default_iface,
            route_src_ip: raw.route_src_ip,
            interfaces,
            disks: raw.disks,
        }
    }
}

fn split_sections(raw: &str) -> Vec<String> {
    let mut sections = Vec::new();
    let mut cur = Vec::new();
    for line in raw.lines() {
        if line.trim() == "---" {
            sections.push(cur.join("\n"));
            cur.clear();
        } else {
            cur.push(line);
        }
    }
    sections.push(cur.join("\n"));
    sections
}

pub fn parse_static(raw: &str) -> MonitorStatic {
    let sections = split_sections(raw);
    let get = |idx: usize| sections.get(idx).map(String::as_str).unwrap_or("").trim();

    let os_raw = get(0);
    let os_name = os_raw
        .lines()
        .find_map(|l| l.strip_prefix("PRETTY_NAME="))
        .map(|v| v.trim().trim_matches('"').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Linux".to_string());

    let kernel = get(1).lines().next().unwrap_or("").trim().to_string();
    let hostname = get(2).lines().next().unwrap_or("").trim().to_string();
    let cpu_cores = get(3).parse::<u32>().unwrap_or(0);
    let mem_total_kb = get(4)
        .split_whitespace()
        .nth(1)
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    let kernel_name = get(5)
        .lines()
        .next()
        .unwrap_or("Linux")
        .trim()
        .to_string();
    let arch = get(6).lines().next().unwrap_or("").trim().to_string();

    let mut cpu_model = String::new();
    let mut cpu_mhz = String::new();
    let mut cpu_cache = String::new();
    let mut cpu_bogomips = String::new();
    for line in get(7).lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let key = k.trim().to_lowercase();
        let val = v.trim().to_string();
        match key.as_str() {
            "model name" if cpu_model.is_empty() => cpu_model = val,
            "cpu mhz" if cpu_mhz.is_empty() => cpu_mhz = val,
            "cache size" if cpu_cache.is_empty() => cpu_cache = val,
            "bogomips" if cpu_bogomips.is_empty() => cpu_bogomips = val,
            _ => {}
        }
    }

    MonitorStatic {
        os_name,
        kernel_name,
        kernel,
        arch,
        hostname,
        cpu_cores,
        cpu_model,
        cpu_mhz,
        cpu_cache,
        cpu_bogomips,
        mem_total_kb,
    }
}

pub fn parse_sample(raw: &str) -> Result<RawSample> {
    let sections = split_sections(raw);
    if sections.len() < 9 {
        return Err(anyhow!(
            "unexpected monitor output: expected 9 sections, got {}",
            sections.len()
        ));
    }

    // 0: /proc/loadavg
    let mut load_avg = [0.0_f64; 3];
    let load_parts: Vec<f64> = sections[0]
        .split_whitespace()
        .take(3)
        .filter_map(|s| s.parse::<f64>().ok())
        .collect();
    for (i, v) in load_parts.into_iter().enumerate() {
        load_avg[i] = v;
    }

    // 1: head -1 /proc/stat -> cpu user nice system idle iowait irq softirq steal
    let mut cpu_fields = [0u64; 8];
    for (i, s) in sections[1].split_whitespace().skip(1).take(8).enumerate() {
        cpu_fields[i] = s.parse::<u64>().unwrap_or(0);
    }

    // 2: /proc/meminfo
    let mut mem_total_kb = 0u64;
    let mut mem_avail_kb: Option<u64> = None;
    let mut mem_free_kb = 0u64;
    let mut buffers_kb = 0u64;
    let mut cached_kb = 0u64;
    let mut swap_total_kb = 0u64;
    let mut swap_free_kb = 0u64;

    for line in sections[2].lines() {
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else { continue };
        let Some(val) = parts.next().and_then(|v| v.parse::<u64>().ok()) else {
            continue;
        };
        match key {
            "MemTotal:" => mem_total_kb = val,
            "MemAvailable:" => mem_avail_kb = Some(val),
            "MemFree:" => mem_free_kb = val,
            "Buffers:" => buffers_kb = val,
            "Cached:" => cached_kb = val,
            "SwapTotal:" => swap_total_kb = val,
            "SwapFree:" => swap_free_kb = val,
            _ => {}
        }
    }
    let avail = mem_avail_kb.unwrap_or(mem_free_kb + buffers_kb + cached_kb);
    let mem_used_kb = mem_total_kb.saturating_sub(avail);
    let swap_used_kb = swap_total_kb.saturating_sub(swap_free_kb);

    // 3: /proc/net/dev (keep ALL interfaces including `lo`; compact panel filters `lo`)
    let mut net_raw = Vec::new();
    for line in sections[3].lines().skip(2) {
        let Some((iface_part, stats_part)) = line.split_once(':') else {
            continue;
        };
        let iface = iface_part.trim();
        if iface.is_empty() {
            continue;
        }
        let nums: Vec<u64> = stats_part
            .split_whitespace()
            .filter_map(|s| s.parse::<u64>().ok())
            .collect();
        if nums.len() >= 9 {
            net_raw.push(RawNetStat {
                iface: iface.to_string(),
                rx_bytes: nums[0],
                tx_bytes: nums[8],
            });
        }
    }

    // 4: df -P -B1 (keep ALL mounts including tmpfs/devtmpfs; compact panel filters virtual fs)
    let mut disks = Vec::new();
    for line in sections[4].lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 6 {
            continue;
        }
        let total_bytes = cols[1].parse::<u64>().unwrap_or(0);
        if total_bytes == 0 {
            continue;
        }
        let used_bytes = cols[2].parse::<u64>().unwrap_or(0);
        let avail_bytes = cols[3].parse::<u64>().unwrap_or(0);
        let used_pct = (used_bytes as f64 / total_bytes as f64) * 100.0;
        let mount = cols[5..].join(" ");
        disks.push(DiskMountStat {
            filesystem: cols[0].to_string(),
            mount,
            total_bytes,
            used_bytes,
            avail_bytes,
            used_pct,
        });
    }

    // 5: /proc/uptime
    let uptime_secs = sections[5]
        .split_whitespace()
        .next()
        .and_then(|s| s.parse::<f64>().ok())
        .map(|f| f as u64)
        .unwrap_or(0);

    // 6 & 7: ps -eo rss,pcpu,comm,args (prefer basename of first arg token; filter `teleport exec` noise)
    let parse_ps = |block: &str| -> Vec<ProcessStat> {
        block
            .lines()
            .skip(1)
            .filter_map(|line| {
                let mut parts = line.split_whitespace();
                let rss_kb = parts.next()?.parse::<u64>().ok()?;
                let cpu_pct = parts.next()?.parse::<f64>().ok()?;
                let comm = parts.next()?;
                let args_tokens: Vec<&str> = parts.collect();
                let full_args = args_tokens.join(" ");

                // Filter out Teleport sampling exec processes and our own ps probe
                if full_args.contains("teleport exec") || full_args.contains("ps -eo rss,pcpu") {
                    return None;
                }

                let display_cmd = args_tokens
                    .first()
                    .map(|first| {
                        let cleaned = first.trim_start_matches('-');
                        cleaned.rsplit('/').next().unwrap_or(cleaned)
                    })
                    .filter(|s| !s.is_empty() && !s.starts_with('['))
                    .unwrap_or(comm)
                    .to_string();

                if display_cmd.is_empty() {
                    return None;
                }
                Some(ProcessStat {
                    rss_kb,
                    cpu_pct,
                    command: display_cmd,
                })
            })
            .take(8)
            .collect()
    };
    let top_by_mem = parse_ps(&sections[6]);
    let top_by_cpu = parse_ps(&sections[7]);

    // 8: ip -4 route get 1.1.1.1 -> "1.1.1.1 via 10.0.0.1 dev eth0 src 10.0.0.5 uid 0"
    let mut default_iface = String::new();
    let mut route_src_ip = String::new();
    let tokens: Vec<&str> = sections[8].split_whitespace().collect();
    for pair in tokens.windows(2) {
        if pair[0] == "dev" && default_iface.is_empty() {
            default_iface = pair[1].to_string();
        } else if pair[0] == "src" && route_src_ip.is_empty() {
            route_src_ip = pair[1].to_string();
        }
    }

    Ok(RawSample {
        load_avg,
        cpu_fields,
        mem_total_kb,
        mem_used_kb,
        swap_total_kb,
        swap_used_kb,
        net_raw,
        disks,
        uptime_secs,
        top_by_mem,
        top_by_cpu,
        default_iface,
        route_src_ip,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const UBUNTU_SAMPLE_FIXTURE: &str = r#"0.42 0.35 0.28 1/312 19482
---
cpu  12000 100 3000 80000 500 10 200 5 0 0
---
MemTotal:        2048000 kB
MemFree:          300000 kB
MemAvailable:     848000 kB
Buffers:           50000 kB
Cached:           450000 kB
SwapTotal:       1048576 kB
SwapFree:         900000 kB
---
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo: 123456    100    0    0    0     0          0         0   123456    100    0    0    0     0       0          0
  eth0: 1000000  2000    0    0    0     0          0         0   500000   1000    0    0    0     0       0          0
---
Filesystem     1-blocks        Used   Available Capacity Mounted on
tmpfs           104857600    1048576  103809024       1% /run
/dev/vda1      42949672960 21474836480 21474836480      50% /
/dev/vdb1      10737418240  9800000000   937418240      92% /data
---
123456.78 240000.12
---
  RSS %CPU COMMAND COMMAND
98304  1.2 teleport /usr/local/bin/teleport start
 7900  0.4 8 /opt/teleport/system/bin/teleport exec -- sh -c cat /proc/loadavg
45056  0.5 nginx /usr/sbin/nginx -g daemon off;
32000  0.3 app-server /opt/app/app-server -c config.toml
24000  0.2 systemd /sbin/init
18000  0.1 sshd sshd: /usr/sbin/sshd -D
12000  0.1 cron /usr/sbin/cron -f
 8000  0.0 rsyslogd /usr/sbin/rsyslogd -n
 4000  0.0 agetty /sbin/agetty
---
  RSS %CPU COMMAND COMMAND
45056 12.5 nginx /usr/sbin/nginx -g daemon off;
 7900  8.1 8 /opt/teleport/system/bin/teleport exec -- sh -c cat /proc/loadavg
98304  1.2 teleport /usr/local/bin/teleport start
32000  0.8 app-server /opt/app/app-server -c config.toml
24000  0.4 systemd /sbin/init
18000  0.2 sshd sshd: /usr/sbin/sshd -D
12000  0.1 cron /usr/sbin/cron -f
 8000  0.0 rsyslogd /usr/sbin/rsyslogd -n
 4000  0.0 agetty /sbin/agetty
---
1.1.1.1 via 192.0.2.1 dev eth0 src 198.51.100.22 uid 0
"#;

    #[test]
    fn test_parse_sample_ubuntu_fixture_and_8field_cpu_breakdown() {
        let raw1 = parse_sample(UBUNTU_SAMPLE_FIXTURE).unwrap();
        assert_eq!(raw1.load_avg, [0.42, 0.35, 0.28]);
        assert_eq!(raw1.mem_total_kb, 2_048_000);
        assert_eq!(raw1.mem_used_kb, 1_200_000);
        assert_eq!(raw1.net_raw.len(), 2); // lo + eth0
        assert_eq!(raw1.disks.len(), 3); // tmpfs + / + /data
        assert_eq!(raw1.top_by_mem.len(), 8);
        assert_eq!(raw1.top_by_cpu.len(), 8);

        let mut delta = MonitorDeltaState::default();
        let t0 = Instant::now();
        let s1 = delta.compute(raw1.clone(), t0, 1000);
        assert!(s1.cpu_pct.is_none());
        assert!(s1.cpu_breakdown.is_none());

        // Second sample 2s later: +1000 total ticks -> user=200(20%), nice=10(1%), sys=100(10%),
        // idle=600(60%), iowait=50(5%), irq=10(1%), softirq=20(2%), steal=10(1%)
        // busy = 1000 - 650 = 350 -> 35.0%
        let mut raw2 = raw1;
        let inc = [200, 10, 100, 600, 50, 10, 20, 10];
        for i in 0..8 {
            raw2.cpu_fields[i] += inc[i];
        }
        raw2.net_raw[1].rx_bytes += 2000;
        raw2.net_raw[1].tx_bytes += 1000;

        let s2 = delta.compute(raw2, t0 + Duration::from_secs(2), 3000);
        assert!((s2.cpu_pct.unwrap() - 35.0).abs() < 0.01);
        let bd = s2.cpu_breakdown.unwrap();
        assert_eq!(
            bd,
            CpuBreakdown {
                user: 20.0,
                nice: 1.0,
                system: 10.0,
                idle: 60.0,
                iowait: 5.0,
                irq: 1.0,
                softirq: 2.0,
                steal: 1.0,
            }
        );
        assert!((s2.interfaces[1].rx_bps - 1000.0).abs() < 0.01);
        assert!((s2.interfaces[1].tx_bps - 500.0).abs() < 0.01);
    }

    #[test]
    fn test_parse_static_with_cpuinfo() {
        let raw = r#"PRETTY_NAME="Debian GNU/Linux 12 (bookworm)"
---
6.1.0-21-amd64
---
node-1
---
4
---
MemTotal:        8096000 kB
---
Linux
---
x86_64
---
model name	: Intel(R) Xeon(R) Gold 6133 CPU @ 2.50GHz
cpu MHz		: 2494.140
cache size	: 28160 KB
bogomips	: 4988.28
"#;
        let st = parse_static(raw);
        assert_eq!(st.os_name, "Debian GNU/Linux 12 (bookworm)");
        assert_eq!(st.kernel_name, "Linux");
        assert_eq!(st.kernel, "6.1.0-21-amd64");
        assert_eq!(st.arch, "x86_64");
        assert_eq!(st.hostname, "node-1");
        assert_eq!(st.cpu_cores, 4);
        assert_eq!(st.cpu_model, "Intel(R) Xeon(R) Gold 6133 CPU @ 2.50GHz");
        assert_eq!(st.cpu_mhz, "2494.140");
        assert_eq!(st.cpu_cache, "28160 KB");
        assert_eq!(st.cpu_bogomips, "4988.28");
        assert_eq!(st.mem_total_kb, 8_096_000);
    }
}
