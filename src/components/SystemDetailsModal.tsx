import type { MonitorSample, MonitorStatic } from '../shared/tauri-api';

interface SystemDetailsModalProps {
  staticInfo: MonitorStatic | null;
  sample: MonitorSample | null;
  fallbackHostname: string;
  onClose: () => void;
}

function fmtSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  let idx = 0;
  let val = bytes;
  while (val >= 1024 && idx < units.length - 1) {
    val /= 1024;
    idx += 1;
  }
  return `${val >= 100 ? val.toFixed(1) : val.toFixed(2)} ${units[idx]}`;
}

export function SystemDetailsModal({
  staticInfo,
  sample,
  fallbackHostname,
  onClose,
}: SystemDetailsModalProps) {
  const bd = sample?.cpuBreakdown;
  const memTotal = (sample?.memTotalKb ?? 0) * 1024;
  const memUsed = (sample?.memUsedKb ?? 0) * 1024;
  const memFree = Math.max(0, memTotal - memUsed);
  const memPct = memTotal > 0 ? ((memUsed / memTotal) * 100).toFixed(1) : '0.0';

  const swapTotal = (sample?.swapTotalKb ?? 0) * 1024;
  const swapUsed = (sample?.swapUsedKb ?? 0) * 1024;
  const swapFree = Math.max(0, swapTotal - swapUsed);
  const swapPct = swapTotal > 0 ? ((swapUsed / swapTotal) * 100).toFixed(1) : '0.0';

  return (
    <div className="modal-overlay" onClick={onClose}>
      <div className="details-modal" onClick={(e) => e.stopPropagation()}>
        <div className="details-header">
          <span>系统详情 — {staticInfo?.hostname || fallbackHostname}</span>
          <button className="mini-btn" onClick={onClose}>
            关闭 ×
          </button>
        </div>

        <div className="details-body tabular">
          {/* 基本信息 */}
          <div className="details-sec">
            <div className="details-sec-title">基本信息</div>
            <div className="details-kv"><span>操作系统：</span><span>{staticInfo?.osName || '--'}</span></div>
            <div className="details-kv"><span>内核：</span><span>{staticInfo?.kernelName || 'Linux'}</span></div>
            <div className="details-kv"><span>内核版本：</span><span>{staticInfo?.kernel || '--'}</span></div>
            <div className="details-kv"><span>硬件架构：</span><span>{staticInfo?.arch || '--'}</span></div>
            <div className="details-kv"><span>主机名：</span><span>{staticInfo?.hostname || fallbackHostname}</span></div>
          </div>

          {/* CPU */}
          <div className="details-sec">
            <div className="details-sec-title">CPU</div>
            <table className="details-table">
              <thead>
                <tr>
                  <th>名称</th>
                  <th style={{ width: 64 }}>核心数</th>
                  <th style={{ width: 96 }}>频率</th>
                  <th style={{ width: 96 }}>缓存</th>
                  <th style={{ width: 96 }}>BogoMips</th>
                </tr>
              </thead>
              <tbody>
                <tr>
                  <td>{staticInfo?.cpuModel || '--'}</td>
                  <td>{staticInfo?.cpuCores ?? '--'}</td>
                  <td>{staticInfo?.cpuMhz ? `${staticInfo.cpuMhz} MHz` : '--'}</td>
                  <td>{staticInfo?.cpuCache || '--'}</td>
                  <td>{staticInfo?.cpuBogomips || '--'}</td>
                </tr>
              </tbody>
            </table>
          </div>

          {/* CPU 占用 */}
          <div className="details-sec">
            <div className="details-sec-title">CPU占用</div>
            <table className="details-table">
              <thead>
                <tr>
                  <th>用户</th>
                  <th>系统</th>
                  <th>Nice</th>
                  <th>空闲</th>
                  <th>IO</th>
                  <th>硬件中断</th>
                  <th>软件中断</th>
                  <th>实时</th>
                </tr>
              </thead>
              <tbody>
                <tr>
                  <td>{bd ? `${bd.user.toFixed(1)}%` : '--'}</td>
                  <td>{bd ? `${bd.system.toFixed(1)}%` : '--'}</td>
                  <td>{bd ? `${bd.nice.toFixed(1)}%` : '--'}</td>
                  <td>{bd ? `${bd.idle.toFixed(1)}%` : '--'}</td>
                  <td>{bd ? `${bd.iowait.toFixed(1)}%` : '--'}</td>
                  <td>{bd ? `${bd.irq.toFixed(1)}%` : '--'}</td>
                  <td>{bd ? `${bd.softirq.toFixed(1)}%` : '--'}</td>
                  <td>{bd ? `${bd.steal.toFixed(1)}%` : '--'}</td>
                </tr>
              </tbody>
            </table>
          </div>

          {/* 内存 & 交换 */}
          <div className="details-sec">
            <div className="details-sec-title">内存与交换</div>
            <div className="details-kv">
              <span>内存：</span>
              <span>
                总量 {fmtSize(memTotal)} | 已使用 {fmtSize(memUsed)} | {memPct}% | 剩余 {fmtSize(memFree)}
              </span>
            </div>
            <div className="details-kv">
              <span>交换：</span>
              <span>
                {swapTotal > 0
                  ? `总量 ${fmtSize(swapTotal)} | 已使用 ${fmtSize(swapUsed)} | ${swapPct}% | 剩余 ${fmtSize(swapFree)}`
                  : '未启用'}
              </span>
            </div>
          </div>

          {/* 网络接口（含 lo） */}
          <div className="details-sec">
            <div className="details-sec-title">网络接口</div>
            <table className="details-table">
              <thead>
                <tr>
                  <th>名称</th>
                  <th>发送</th>
                  <th>接收</th>
                  <th>发送速度</th>
                  <th>接收速度</th>
                </tr>
              </thead>
              <tbody>
                {(sample?.interfaces ?? []).map((nic) => (
                  <tr key={nic.iface}>
                    <td>{nic.iface}</td>
                    <td>{fmtSize(nic.txBytes)}</td>
                    <td>{fmtSize(nic.rxBytes)}</td>
                    <td>{fmtSize(nic.txBps)}/s</td>
                    <td>{fmtSize(nic.rxBps)}/s</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>

          {/* 文件系统（含 tmpfs / devtmpfs 全部挂载） */}
          <div className="details-sec">
            <div className="details-sec-title">文件系统</div>
            <table className="details-table">
              <thead>
                <tr>
                  <th>名称</th>
                  <th>大小</th>
                  <th>已用</th>
                  <th>百分比</th>
                  <th>可用</th>
                  <th>挂载点</th>
                </tr>
              </thead>
              <tbody>
                {(sample?.disks ?? []).map((d) => (
                  <tr key={`${d.filesystem}-${d.mount}`}>
                    <td>{d.filesystem}</td>
                    <td>{fmtSize(d.totalBytes)}</td>
                    <td>{fmtSize(d.usedBytes)}</td>
                    <td className={d.usedPct > 90 ? 'text-danger' : d.usedPct > 80 ? 'text-warn' : ''}>
                      {d.usedPct.toFixed(1)}%
                    </td>
                    <td>{fmtSize(d.availBytes)}</td>
                    <td>{d.mount}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </div>
      </div>
    </div>
  );
}
