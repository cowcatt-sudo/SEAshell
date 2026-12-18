import { useEffect, useMemo, useRef, useState } from 'react';
import { writeText } from '@tauri-apps/plugin-clipboard-manager';
import {
  tshellApi,
  type HostNodeDto,
  type MonitorSample,
  type MonitorStatic,
} from '../shared/tauri-api';
import { SystemDetailsModal } from './SystemDetailsModal';

export interface PingPoint {
  ms: number | null; // null = loss/timeout
}

interface MonitorPanelProps {
  connId: string | null;
  connected: boolean;
  node: HostNodeDto | null;
  pingMs: number | null;
  pingPoints: PingPoint[];
  onDisplayIpChange?: (connId: string, ip: string) => void;
}

interface NetPoint {
  rx: number;
  tx: number;
}

const MAX_POINTS = 120;
const VIRTUAL_FS_PREFIXES = ['tmpfs', 'devtmpfs', 'udev', 'squashfs', 'overlay'];

function fmtBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0B';
  const units = ['B', 'K', 'M', 'G', 'T'];
  let idx = 0;
  let val = bytes;
  while (val >= 1024 && idx < units.length - 1) {
    val /= 1024;
    idx += 1;
  }
  return `${val >= 100 ? val.toFixed(0) : val >= 10 ? val.toFixed(1) : val.toFixed(2)}${units[idx]}`;
}

function fmtShortRate(bps: number): string {
  if (!Number.isFinite(bps) || bps <= 0) return '0K';
  if (bps < 1024) return `${Math.round(bps)}B`;
  const kb = bps / 1024;
  if (kb < 1024) return `${kb >= 100 ? kb.toFixed(0) : kb.toFixed(1)}K`;
  const mb = kb / 1024;
  return `${mb >= 100 ? mb.toFixed(0) : mb.toFixed(1)}M`;
}

function fmtUptime(secs: number): string {
  const d = Math.floor(secs / 86400);
  const h = Math.floor((secs % 86400) / 3600);
  const m = Math.floor((secs % 3600) / 60);
  if (d > 0) return `${d}天 ${h}时 ${m}分`;
  if (h > 0) return `${h}时 ${m}分`;
  return `${m}分`;
}

function isPrivateIp(raw: string): boolean {
  const host = raw.split(':')[0].trim();
  if (!/^\d{1,3}(\.\d{1,3}){3}$/.test(host)) return true;
  const [a, b] = host.split('.').map(Number);
  if (a === 10 || a === 127) return true;
  if (a === 192 && b === 168) return true;
  if (a === 172 && b >= 16 && b <= 31) return true;
  if (a === 100 && b >= 64 && b <= 127) return true;
  return false;
}

function resolveDisplayIp(
  node: HostNodeDto | null,
  sample: MonitorSample | null,
): { ip: string; isLocalFallback: boolean } {
  if (node) {
    if (node.publicIp?.trim()) {
      return { ip: node.publicIp.trim(), isLocalFallback: false };
    }
    const labelIp = node.labels.ip || node.labels.public_ip || node.labels.addr;
    if (labelIp?.trim()) {
      return { ip: labelIp.trim(), isLocalFallback: false };
    }
    if (node.addr?.trim() && !isPrivateIp(node.addr)) {
      return { ip: node.addr.split(':')[0].trim(), isLocalFallback: false };
    }
  }
  if (sample?.routeSrcIp) {
    return { ip: sample.routeSrcIp, isLocalFallback: true };
  }
  return { ip: '--', isLocalFallback: false };
}

function niceCeil(val: number): number {
  if (val <= 0) return 30;
  const exp = Math.pow(10, Math.floor(Math.log10(val)));
  const frac = val / exp;
  const nice = frac <= 1.2 ? 1.2 : frac <= 2 ? 2 : frac <= 3 ? 3 : frac <= 6 ? 6 : 10;
  return nice * exp;
}

export function MonitorPanel({
  connId,
  connected,
  node,
  pingMs,
  pingPoints,
  onDisplayIpChange,
}: MonitorPanelProps) {
  const [collapsed, setCollapsed] = useState(false);
  const [paused, setPaused] = useState(false);
  const [width, setWidth] = useState(310);
  const [procSort, setProcSort] = useState<'mem' | 'cpu'>('mem');
  const [selectedIface, setSelectedIface] = useState<string>('');
  const [copied, setCopied] = useState(false);
  const [detailsOpen, setDetailsOpen] = useState(false);

  const [chartCssWidth, setChartCssWidth] = useState(280);
  const [lastSampleAt, setLastSampleAt] = useState<number | null>(null);
  const [nowSec, setNowSec] = useState(() => Math.floor(Date.now() / 1000));

  const [staticInfo, setStaticInfo] = useState<MonitorStatic | null>(null);
  const [sample, setSample] = useState<MonitorSample | null>(null);
  const [degraded, setDegraded] = useState(false);
  const [errorText, setErrorText] = useState<string | null>(null);

  const staticCacheRef = useRef<Record<string, MonitorStatic>>({});
  const historyRef = useRef<Record<string, Record<string, NetPoint[]>>>({});
  const netCanvasRef = useRef<HTMLCanvasElement | null>(null);
  const pingCanvasRef = useRef<HTMLCanvasElement | null>(null);
  const chartWrapRef = useRef<HTMLDivElement | null>(null);
  const onDisplayIpRef = useRef(onDisplayIpChange);
  onDisplayIpRef.current = onDisplayIpChange;

  useEffect(() => {
    const id = window.setInterval(() => setNowSec(Math.floor(Date.now() / 1000)), 1000);
    return () => window.clearInterval(id);
  }, []);

  // 监听 disconnected 清理对应 connId 的缓存
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    tshellApi
      .onConnState((ev) => {
        if (ev.state === 'disconnected') {
          delete staticCacheRef.current[ev.connId];
          delete historyRef.current[ev.connId];
        }
      })
      .then((fn) => {
        unlisten = fn;
      });
    return () => {
      unlisten?.();
    };
  }, []);

  // ResizeObserver 跟随面板宽度
  useEffect(() => {
    const wrap = chartWrapRef.current;
    if (!wrap || collapsed) return;
    const ro = new ResizeObserver((entries) => {
      const w = Math.floor(entries[0]?.contentRect.width ?? 280);
      if (w > 60) setChartCssWidth(w);
    });
    ro.observe(wrap);
    return () => ro.disconnect();
  }, [collapsed, connId, connected]);

  const startResize = (e: React.MouseEvent) => {
    e.preventDefault();
    const startX = e.clientX;
    const startW = width;
    const onMove = (ev: MouseEvent) => {
      const next = Math.min(420, Math.max(240, startW + (startX - ev.clientX)));
      setWidth(next);
    };
    const onUp = () => {
      window.removeEventListener('mousemove', onMove);
      window.removeEventListener('mouseup', onUp);
    };
    window.addEventListener('mousemove', onMove);
    window.addEventListener('mouseup', onUp);
  };

  // 静态信息：每连接采一次
  useEffect(() => {
    setSample(null);
    setLastSampleAt(null);
    setErrorText(null);
    setDegraded(false);
    setSelectedIface('');

    if (!connId || !connected) {
      setStaticInfo(null);
      return;
    }

    const cached = staticCacheRef.current[connId];
    if (cached) {
      setStaticInfo(cached);
      return;
    }

    let cancelled = false;
    setStaticInfo(null);
    tshellApi
      .monitorStatic(connId)
      .then((st) => {
        if (!cancelled) {
          staticCacheRef.current[connId] = st;
          setStaticInfo(st);
        }
      })
      .catch(() => {});

    return () => {
      cancelled = true;
    };
  }, [connId, connected]);

  // 动态采样：仅对激活且未折叠/未暂停的连接，2s 轮询（连续 3 次失败降频 10s）
  useEffect(() => {
    if (!connId || !connected || collapsed || paused) return;

    let cancelled = false;
    let timerId: number | null = null;
    let failCount = 0;

    const tick = async () => {
      if (cancelled) return;
      try {
        const s = await tshellApi.monitorSample(connId);
        if (cancelled) return;
        failCount = 0;
        setDegraded(false);
        setErrorText(null);
        setSample(s);
        setLastSampleAt(Math.floor(Date.now() / 1000));

        if (!historyRef.current[connId]) historyRef.current[connId] = {};
        const connHist = historyRef.current[connId];
        for (const nic of s.interfaces) {
          if (!connHist[nic.iface]) connHist[nic.iface] = [];
          connHist[nic.iface].push({ rx: nic.rxBps, tx: nic.txBps });
          if (connHist[nic.iface].length > MAX_POINTS) {
            connHist[nic.iface].shift();
          }
        }
      } catch (err) {
        if (cancelled) return;
        failCount += 1;
        setErrorText(String(err));
        if (failCount >= 3) setDegraded(true);
      }

      if (!cancelled) {
        timerId = window.setTimeout(tick, failCount >= 3 ? 10_000 : 2_000);
      }
    };

    void tick();

    return () => {
      cancelled = true;
      if (timerId !== null) window.clearTimeout(timerId);
    };
  }, [connId, connected, collapsed, paused]);

  // 紧凑面板过滤掉 lo
  const nonLoInterfaces = useMemo(
    () => (sample?.interfaces ?? []).filter((i) => i.iface !== 'lo'),
    [sample],
  );

  const activeIface = useMemo(() => {
    if (selectedIface && nonLoInterfaces.some((i) => i.iface === selectedIface)) {
      return selectedIface;
    }
    if (sample?.defaultIface && nonLoInterfaces.some((i) => i.iface === sample.defaultIface)) {
      return sample.defaultIface;
    }
    return nonLoInterfaces[0]?.iface ?? '';
  }, [nonLoInterfaces, sample?.defaultIface, selectedIface]);

  const activeNet = useMemo(
    () => nonLoInterfaces.find((i) => i.iface === activeIface) ?? null,
    [nonLoInterfaces, activeIface],
  );

  // 紧凑面板过滤虚拟文件系统
  const physicalDisks = useMemo(
    () =>
      (sample?.disks ?? []).filter((d) => {
        const fs = d.filesystem.toLowerCase();
        return !VIRTUAL_FS_PREFIXES.some((p) => fs === p || fs.startsWith(p));
      }),
    [sample],
  );

  // 2. FinalShell 风格网卡柱状图（高 90px，左 Y 轴 3 刻度虚线，120 点右进左推，上传橙/下载绿叠画）
  useEffect(() => {
    const canvas = netCanvasRef.current;
    if (!canvas || !connId || !activeIface) return;
    const ctx = canvas.getContext('2d');
    if (!ctx) return;

    const dpr = window.devicePixelRatio || 1;
    const cssW = Math.max(120, chartCssWidth);
    const cssH = 90;
    canvas.width = Math.round(cssW * dpr);
    canvas.height = Math.round(cssH * dpr);
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, cssW, cssH);

    const pts = historyRef.current[connId]?.[activeIface] ?? [];
    const padLeft = 36;
    const padTop = 8;
    const padBottom = 4;
    const plotW = cssW - padLeft - 2;
    const plotH = cssH - padTop - padBottom;

    const rawMax = Math.max(3 * 1024, ...pts.map((p) => Math.max(p.rx, p.tx)));
    const maxVal = niceCeil(rawMax);

    // 3 条 Y 轴刻度 + 浅灰虚线
    ctx.font = '10px Segoe UI, sans-serif';
    ctx.fillStyle = '#6b7280';
    ctx.textAlign = 'right';
    ctx.textBaseline = 'middle';
    for (let i = 1; i <= 3; i++) {
      const val = (maxVal * i) / 3;
      const y = padTop + plotH - (plotH * i) / 3;
      ctx.fillText(fmtShortRate(val), padLeft - 4, y);

      ctx.save();
      ctx.strokeStyle = '#e5e7eb';
      ctx.setLineDash([3, 3]);
      ctx.beginPath();
      ctx.moveTo(padLeft, y);
      ctx.lineTo(cssW - 2, y);
      ctx.stroke();
      ctx.restore();
    }

    // 柱状图：从右侧对齐向左推，最多 120 根
    const barW = Math.max(1, plotW / MAX_POINTS);
    const offsetSlots = MAX_POINTS - pts.length;
    pts.forEach((p, idx) => {
      const x = padLeft + (offsetSlots + idx) * barW;
      const hRx = Math.min(plotH, (p.rx / maxVal) * plotH);
      const hTx = Math.min(plotH, (p.tx / maxVal) * plotH);
      const wDraw = Math.max(1, barW - 0.3);

      // 谁高谁画在底下
      if (hTx >= hRx) {
        if (hTx > 0.5) {
          ctx.fillStyle = 'rgba(240, 173, 78, 0.7)';
          ctx.fillRect(x, padTop + plotH - hTx, wDraw, hTx);
        }
        if (hRx > 0.5) {
          ctx.fillStyle = 'rgba(92, 184, 92, 0.7)';
          ctx.fillRect(x, padTop + plotH - hRx, wDraw, hRx);
        }
      } else {
        if (hRx > 0.5) {
          ctx.fillStyle = 'rgba(92, 184, 92, 0.7)';
          ctx.fillRect(x, padTop + plotH - hRx, wDraw, hRx);
        }
        if (hTx > 0.5) {
          ctx.fillStyle = 'rgba(240, 173, 78, 0.7)';
          ctx.fillRect(x, padTop + plotH - hTx, wDraw, hTx);
        }
      }
    });
  }, [connId, activeIface, sample, chartCssWidth]);

  // 3. FinalShell 风格延迟柱状图（高 70px，左 Y 轴 最大/中位/最小 3 刻度，蓝灰柱 + 丢包红柱）
  useEffect(() => {
    const canvas = pingCanvasRef.current;
    if (!canvas || !connId) return;
    const ctx = canvas.getContext('2d');
    if (!ctx) return;

    const dpr = window.devicePixelRatio || 1;
    const cssW = Math.max(120, chartCssWidth);
    const cssH = 70;
    canvas.width = Math.round(cssW * dpr);
    canvas.height = Math.round(cssH * dpr);
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, cssW, cssH);

    const padLeft = 36;
    const padTop = 8;
    const padBottom = 6;
    const plotW = cssW - padLeft - 2;
    const plotH = cssH - padTop - padBottom;

    const validMs = pingPoints.map((p) => p.ms).filter((v): v is number => v !== null);
    const minMs = validMs.length ? Math.min(...validMs) : 0;
    const maxMs = validMs.length ? Math.max(...validMs, minMs + 10) : 100;
    const midMs = (minMs + maxMs) / 2;

    const ticks = [
      { label: `${Math.round(maxMs)}`, y: padTop },
      { label: `${midMs % 1 === 0 ? midMs : midMs.toFixed(1)}`, y: padTop + plotH / 2 },
      { label: `${Math.round(minMs)}`, y: padTop + plotH },
    ];

    ctx.font = '10px Segoe UI, sans-serif';
    ctx.fillStyle = '#6b7280';
    ctx.textAlign = 'right';
    ctx.textBaseline = 'middle';
    for (const tk of ticks) {
      ctx.fillText(tk.label, padLeft - 4, tk.y);
      ctx.save();
      ctx.strokeStyle = '#e5e7eb';
      ctx.setLineDash([3, 3]);
      ctx.beginPath();
      ctx.moveTo(padLeft, tk.y);
      ctx.lineTo(cssW - 2, tk.y);
      ctx.stroke();
      ctx.restore();
    }

    const barW = Math.max(1, plotW / MAX_POINTS);
    const offsetSlots = MAX_POINTS - pingPoints.length;
    const span = Math.max(1, maxMs);

    pingPoints.forEach((pt, idx) => {
      const x = padLeft + (offsetSlots + idx) * barW;
      const wDraw = Math.max(1, barW - 0.3);
      if (pt.ms === null) {
        ctx.fillStyle = '#d9534f';
        ctx.fillRect(x, padTop, wDraw, plotH);
      } else {
        const hBar = Math.max(2, Math.min(plotH, (pt.ms / span) * plotH));
        ctx.fillStyle = '#8fa8c8';
        ctx.fillRect(x, padTop + plotH - hBar, wDraw, hBar);
      }
    });
  }, [connId, pingPoints, chartCssWidth]);

  const { ip: displayIp, isLocalFallback } = resolveDisplayIp(node, sample);

  useEffect(() => {
    if (connId && displayIp !== '--') {
      onDisplayIpRef.current?.(connId, displayIp);
    }
  }, [connId, displayIp]);

  const handleCopyIp = async () => {
    if (displayIp === '--') return;
    await writeText(displayIp).catch(() => {});
    setCopied(true);
    window.setTimeout(() => setCopied(false), 1200);
  };

  if (collapsed) {
    return (
      <div className="monitor-collapsed" onClick={() => setCollapsed(false)} title="展开系统信息面板">
        <span>«</span>
        <span className="monitor-collapsed-label">系统信息</span>
      </div>
    );
  }

  const memPct =
    sample && sample.memTotalKb > 0 ? (sample.memUsedKb / sample.memTotalKb) * 100 : 0;
  const swapPct =
    sample && sample.swapTotalKb > 0 ? (sample.swapUsedKb / sample.swapTotalKb) * 100 : 0;
  const procs = (procSort === 'mem' ? sample?.topByMem : sample?.topByCpu)?.slice(0, 8) ?? [];
  const maxRss = Math.max(1, ...procs.map((p) => p.rssKb));
  const maxCpu = Math.max(0.1, ...procs.map((p) => p.cpuPct));
  const pingLossCount = pingPoints.filter((p) => p.ms === null).length;

  return (
    <>
      <aside className="monitor-panel" style={{ width }}>
        <div className="monitor-resizer" onMouseDown={startResize} />
        <div className="monitor-header">
          <span className="monitor-title">
            系统信息
            {lastSampleAt !== null && (
              <span className="m-ago tabular">{Math.max(0, nowSec - lastSampleAt)}s 前</span>
            )}
            {degraded && <span className="badge-warn">10s</span>}
          </span>
          <div className="monitor-header-actions">
            {connId && connected && (
              <button className="mini-btn" onClick={() => setDetailsOpen(true)}>
                详情
              </button>
            )}
            <button
              className={`mini-btn ${paused ? 'active' : ''}`}
              onClick={() => setPaused((p) => !p)}
            >
              {paused ? '恢复' : '暂停'}
            </button>
            <button className="mini-btn" onClick={() => setCollapsed(true)} title="折叠面板">
              »
            </button>
          </div>
        </div>

        {!connId || !connected ? (
          <div className="monitor-empty">当前标签页未连接</div>
        ) : (
          <div className="monitor-body">
            {errorText && (
              <div className="monitor-err" title={errorText}>
                采集异常（不中断终端）
              </div>
            )}

            {/* 1. 基础信息 */}
            <div className="m-section">
              <div className="m-kv">
                <span className="m-k">IP</span>
                <span className="m-v tabular">
                  {displayIp}
                  {isLocalFallback && <span className="badge-local">本机地址</span>}
                  {displayIp !== '--' && (
                    <button className="copy-mini" onClick={handleCopyIp}>
                      {copied ? '已复制' : '复制'}
                    </button>
                  )}
                </span>
              </div>
              <div className="m-kv">
                <span className="m-k">主机</span>
                <span className="m-v">{staticInfo?.hostname || node?.hostname || '--'}</span>
              </div>
              <div className="m-kv">
                <span className="m-k">系统</span>
                <span
                  className="m-v"
                  title={staticInfo ? `${staticInfo.osName} · ${staticInfo.kernel}` : ''}
                >
                  {staticInfo
                    ? `${staticInfo.osName}${staticInfo.kernel ? ` · ${staticInfo.kernel}` : ''}`
                    : '--'}
                </span>
              </div>
              <div className="m-kv">
                <span className="m-k">运行</span>
                <span className="m-v tabular">
                  {sample ? fmtUptime(sample.uptimeSecs) : '--'}
                  {staticInfo?.cpuCores ? ` · ${staticInfo.cpuCores}核` : ''}
                </span>
              </div>
            </div>

            {/* 2. 负载 / CPU / 内存 / 交换 */}
            <div className="m-section">
              <div className="m-kv">
                <span className="m-k">负载</span>
                <span className="m-v tabular">
                  {sample
                    ? `${sample.loadAvg[0].toFixed(2)}  ${sample.loadAvg[1].toFixed(2)}  ${sample.loadAvg[2].toFixed(2)}`
                    : '--'}
                </span>
              </div>

              <div className="m-bar-row">
                <span className="m-k">CPU</span>
                <div className="m-bar">
                  <div className="m-fill cpu" style={{ width: `${sample?.cpuPct ?? 0}%` }} />
                </div>
                <span className="m-bar-val tabular">
                  {sample?.cpuPct !== null && sample?.cpuPct !== undefined
                    ? `${sample.cpuPct.toFixed(1)}%`
                    : '--'}
                </span>
              </div>

              <div className="m-bar-row">
                <span className="m-k">内存</span>
                <div className="m-bar">
                  <div
                    className={`m-fill ${memPct > 90 ? 'danger' : memPct > 80 ? 'warn' : 'mem'}`}
                    style={{ width: `${Math.min(100, memPct)}%` }}
                  />
                </div>
                <span className="m-bar-val tabular">
                  {sample
                    ? `${fmtBytes(sample.memUsedKb * 1024)}/${fmtBytes(sample.memTotalKb * 1024)}`
                    : '--'}
                </span>
              </div>

              <div className="m-bar-row">
                <span className="m-k">交换</span>
                <div className="m-bar">
                  <div
                    className={`m-fill ${swapPct > 90 ? 'danger' : 'swap'}`}
                    style={{ width: `${Math.min(100, swapPct)}%` }}
                  />
                </div>
                <span className="m-bar-val tabular">
                  {sample
                    ? sample.swapTotalKb > 0
                      ? `${fmtBytes(sample.swapUsedKb * 1024)}/${fmtBytes(sample.swapTotalKb * 1024)}`
                      : '未启用'
                    : '--'}
                </span>
              </div>
            </div>

            {/* 3. FinalShell 风格进程 Top（点击表头排序 + 单元格内嵌右向左比例条） */}
            <div className="m-section">
              <table className="fs-proc-table tabular">
                <thead>
                  <tr>
                    <th
                      className={`fs-th-mem ${procSort === 'mem' ? 'sorted' : ''}`}
                      style={{ width: 64 }}
                      onClick={() => setProcSort('mem')}
                    >
                      内存
                    </th>
                    <th
                      className={`fs-th-cpu ${procSort === 'cpu' ? 'sorted' : ''}`}
                      style={{ width: 52 }}
                      onClick={() => setProcSort('cpu')}
                    >
                      CPU
                    </th>
                    <th className="fs-th-cmd">命令</th>
                  </tr>
                </thead>
                <tbody>
                  {procs.map((p, idx) => {
                    const memW = Math.min(100, (p.rssKb / maxRss) * 100);
                    const cpuW = Math.min(100, (p.cpuPct / maxCpu) * 100);
                    return (
                      <tr key={`${p.command}-${idx}`}>
                        <td className="fs-num-cell">
                          <div className="fs-bar mem" style={{ width: `${memW}%` }} />
                          <span className="fs-num-val">{fmtBytes(p.rssKb * 1024)}</span>
                        </td>
                        <td className="fs-num-cell">
                          <div className="fs-bar cpu" style={{ width: `${cpuW}%` }} />
                          <span className="fs-num-val">{p.cpuPct.toFixed(1)}%</span>
                        </td>
                        <td className="m-cmd" title={p.command}>
                          {p.command}
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>

            {/* 4. FinalShell 风格网卡柱状图 */}
            <div className="m-section">
              <div className="m-sec-head">
                <div className="fs-net-head tabular">
                  <span className="fs-net-up">↑ {activeNet ? fmtShortRate(activeNet.txBps) : '0K'}</span>
                  <span className="fs-net-down">↓ {activeNet ? fmtShortRate(activeNet.rxBps) : '0K'}</span>
                </div>
                <select
                  className="m-select"
                  value={activeIface}
                  onChange={(e) => setSelectedIface(e.target.value)}
                >
                  {nonLoInterfaces.map((nic) => (
                    <option key={nic.iface} value={nic.iface}>
                      {nic.iface}
                    </option>
                  ))}
                </select>
              </div>
              <div ref={chartWrapRef} style={{ width: '100%' }}>
                <canvas ref={netCanvasRef} className="fs-net-canvas" />
              </div>
            </div>

            {/* 5. FinalShell 风格延迟柱状图 */}
            <div className="m-section">
              <div className="m-sec-head">
                <span className="fs-ping-val tabular">
                  {pingMs !== null ? `${pingMs}ms` : '--'}
                  <span className="fs-ping-loss">
                    {' '}
                    · 丢包 {pingLossCount}/{pingPoints.length}
                  </span>
                </span>
                <span className="m-muted" style={{ fontWeight: 400 }}>
                  本机
                </span>
              </div>
              <canvas ref={pingCanvasRef} className="fs-ping-canvas" />
            </div>

            {/* 6. 磁盘（紧凑面板过滤虚拟文件系统） */}
            <div className="m-section">
              <div className="m-sec-head">
                <span>磁盘</span>
              </div>
              <table className="m-table tabular">
                <thead>
                  <tr>
                    <th>挂载点</th>
                    <th>可用/大小</th>
                    <th style={{ width: 62 }}>使用率</th>
                  </tr>
                </thead>
                <tbody>
                  {physicalDisks.map((d) => {
                    const danger = d.usedPct > 90;
                    const warn = !danger && d.usedPct > 80;
                    return (
                      <tr key={d.mount}>
                        <td className="m-cmd" title={d.mount}>
                          {d.mount}
                        </td>
                        <td>
                          {fmtBytes(d.availBytes)}/{fmtBytes(d.totalBytes)}
                        </td>
                        <td>
                          <div className="m-disk-cell">
                            <div className="m-bar">
                              <div
                                className={`m-fill ${danger ? 'danger' : warn ? 'warn' : 'disk'}`}
                                style={{ width: `${Math.min(100, d.usedPct)}%` }}
                              />
                            </div>
                            <span className={danger ? 'text-danger' : warn ? 'text-warn' : ''}>
                              {d.usedPct.toFixed(0)}%
                            </span>
                          </div>
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
          </div>
        )}
      </aside>

      {detailsOpen && (
        <SystemDetailsModal
          staticInfo={staticInfo}
          sample={sample}
          fallbackHostname={node?.hostname || '--'}
          onClose={() => setDetailsOpen(false)}
        />
      )}
    </>
  );
}
