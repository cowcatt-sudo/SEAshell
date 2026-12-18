import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { writeText } from '@tauri-apps/plugin-clipboard-manager';
import { open as openDialog } from '@tauri-apps/plugin-dialog';
import { getCurrentWebview } from '@tauri-apps/api/webview';
import {
  tshellApi,
  type FileEntry,
  type TransferProgressEvent,
} from '../shared/tauri-api';
import { CodeEditorModal } from './CodeEditorModal';

interface FileManagerProps {
  connId: string | null;
  connected: boolean;
  activeSessionId: string | null;
  visible: boolean;
  onPrompt: (title: string, placeholder: string, initial: string, cb: (val: string) => void) => void;
  onConfirm: (title: string, message: string, cb: () => void) => void;
  onAlert: (title: string, message: string) => void;
}

type SortKey = 'name' | 'size' | 'kind' | 'mtimeMs' | 'permissions' | 'owner';

const encoder = new TextEncoder();
const decoder = new TextDecoder('utf-8', { fatal: false });

function fmtSize(bytes: number): string {
  if (bytes <= 0) return '0 B';
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  let i = 0;
  let v = bytes;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i += 1;
  }
  return `${v >= 100 ? v.toFixed(0) : v >= 10 ? v.toFixed(1) : v.toFixed(2)} ${units[i]}`;
}

function fmtTime(ms: number): string {
  if (!ms) return '--';
  const d = new Date(ms);
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

function parentOf(p: string): string {
  const cleaned = p.replace(/\/+$/, '');
  if (!cleaned || cleaned === '/') return '/';
  const idx = cleaned.lastIndexOf('/');
  return idx <= 0 ? '/' : cleaned.slice(0, idx);
}

function joinRemote(dir: string, name: string): string {
  const base = dir.replace(/\/+$/, '');
  return base ? `${base}/${name}` : `/${name}`;
}

function posixSingleQuote(s: string): string {
  return `'${s.replace(/'/g, `'\\''`)}'`;
}

function baseNameLocal(localPath: string): string {
  const parts = localPath.split(/[\\/]/);
  return parts[parts.length - 1] || 'file';
}

function kindLabel(e: FileEntry): string {
  if (e.kind === 'dir') return '目录';
  if (e.kind === 'symlink') return e.linkIsDir ? '链接(目录)' : '链接';
  if (e.kind === 'file') return '文件';
  return '其他';
}

export function FileManager({
  connId,
  connected,
  activeSessionId,
  visible,
  onPrompt,
  onConfirm,
  onAlert,
}: FileManagerProps) {
  const [curPath, setCurPath] = useState('/root');
  const [pathInput, setPathInput] = useState('/root');
  const [entries, setEntries] = useState<FileEntry[]>([]);
  const [sftpMode, setSftpMode] = useState<'sftp' | 'fallback'>('sftp');
  const [loading, setLoading] = useState(false);
  const [showHidden, setShowHidden] = useState(false);

  const [sortKey, setSortKey] = useState<SortKey>('name');
  const [sortAsc, setSortAsc] = useState(true);
  const [selectedPaths, setSelectedPaths] = useState<string[]>([]);
  const lastClickedIdxRef = useRef<number | null>(null);

  // 每连接路径历史（最多 20 条）
  const [historyByConn, setHistoryByConn] = useState<Record<string, string[]>>({});
  const [historyOpen, setHistoryOpen] = useState(false);

  // 左侧懒加载目录树：记录每个已展开目录的子目录
  const [treeChildren, setTreeChildren] = useState<Record<string, FileEntry[]>>({});
  const [expandedDirs, setExpandedDirs] = useState<Record<string, boolean>>({ '/': false });

  // 右键菜单、chmod 弹窗、CodeMirror 6 编辑器弹窗
  const [ctxMenu, setCtxMenu] = useState<{ entry: FileEntry | null; x: number; y: number } | null>(
    null,
  );
  const [chmodTarget, setChmodTarget] = useState<{ entry: FileEntry; octal: string } | null>(null);
  const [editorState, setEditorState] = useState<{ path: string; content: string } | null>(null);

  // 传输队列
  const [transfers, setTransfers] = useState<TransferProgressEvent[]>([]);
  const [dragHover, setDragHover] = useState(false);
  const [downloadDir, setDownloadDir] = useState('');

  const curPathRef = useRef(curPath);
  curPathRef.current = curPath;
  const connIdRef = useRef(connId);
  connIdRef.current = connId;
  const connectedRef = useRef(connected);
  connectedRef.current = connected;
  const visibleRef = useRef(visible);
  visibleRef.current = visible;

  useEffect(() => {
    tshellApi
      .defaultDownloadDir()
      .then((d) => setDownloadDir(d))
      .catch(() => {});
  }, []);

  // 点击空白处关闭右键菜单/历史下拉
  useEffect(() => {
    const close = () => {
      setCtxMenu(null);
      setHistoryOpen(false);
    };
    window.addEventListener('click', close);
    return () => window.removeEventListener('click', close);
  }, []);

  const loadDir = useCallback(
    async (targetPath: string, recordHistory = true) => {
      if (!connId || !connected) return;
      const normalized = targetPath.trim() || '/';
      setLoading(true);
      try {
        const res = await tshellApi.sftpList(connId, normalized);
        setEntries(res.entries);
        setSftpMode(res.mode);
        setCurPath(normalized);
        setPathInput(normalized);
        setSelectedPaths([]);
        lastClickedIdxRef.current = null;

        // 同步更新目录树当前目录子目录缓存
        const subdirs = res.entries.filter((e) => e.kind === 'dir' || e.linkIsDir);
        setTreeChildren((prev) => ({ ...prev, [normalized]: subdirs }));

        if (recordHistory) {
          setHistoryByConn((prev) => {
            const list = prev[connId] ?? [];
            const next = [normalized, ...list.filter((p) => p !== normalized)].slice(0, 20);
            return { ...prev, [connId]: next };
          });
        }
      } catch (err) {
        onAlert('目录读取失败', String(err));
      } finally {
        setLoading(false);
      }
    },
    [connId, connected, onAlert],
  );

  // 切换连接或首次打开文件 Tab 时加载默认 /root（或上次目录）
  useEffect(() => {
    if (!connId || !connected) {
      setEntries([]);
      setTreeChildren({});
      return;
    }
    if (!visible) return;
    const lastPath = historyByConn[connId]?.[0] || '/root';
    void loadDir(lastPath, true);
    // 仅在 connId / connected / visible 切换时触发
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [connId, connected, visible]);

  // 订阅传输进度事件（完成项 10 秒后自动淡出移除）
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    tshellApi
      .onTransferProgress((ev) => {
        setTransfers((prev) => {
          const idx = prev.findIndex((t) => t.taskId === ev.taskId);
          if (idx >= 0) {
            const copy = [...prev];
            copy[idx] = ev;
            return copy;
          }
          return [ev, ...prev];
        });

        if (ev.status === 'completed') {
          if (ev.direction === 'upload' && ev.connId === connIdRef.current) {
            void loadDir(curPathRef.current, false);
          }
          window.setTimeout(() => {
            setTransfers((prev) => prev.filter((t) => t.taskId !== ev.taskId));
          }, 10_000);
        }
      })
      .then((fn) => {
        unlisten = fn;
      });
    return () => {
      unlisten?.();
    };
  }, [loadDir]);

  // 监听 Tauri 原生拖拽上传（从资源管理器拖文件进窗口）
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    getCurrentWebview()
      .onDragDropEvent((event) => {
        if (!visibleRef.current || !connectedRef.current || !connIdRef.current) return;
        if (event.payload.type === 'enter' || event.payload.type === 'over') {
          setDragHover(true);
        } else if (event.payload.type === 'leave') {
          setDragHover(false);
        } else if (event.payload.type === 'drop') {
          setDragHover(false);
          const cid = connIdRef.current;
          const dir = curPathRef.current;
          for (const localPath of event.payload.paths) {
            const name = baseNameLocal(localPath);
            const remotePath = joinRemote(dir, name);
            const taskId = `up-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`;
            tshellApi.sftpUpload(cid, taskId, localPath, remotePath).catch((err) => {
              onAlert('上传失败', String(err));
            });
          }
        }
      })
      .then((fn) => {
        unlisten = fn;
      })
      .catch(() => {});

    return () => {
      unlisten?.();
    };
  }, [onAlert]);

  const toggleTreeDir = async (dirPath: string) => {
    const nextOpen = !expandedDirs[dirPath];
    setExpandedDirs((prev) => ({ ...prev, [dirPath]: nextOpen }));
    if (nextOpen && !treeChildren[dirPath] && connId && connected) {
      try {
        const res = await tshellApi.sftpList(connId, dirPath);
        const subdirs = res.entries
          .filter((e) => e.kind === 'dir' || e.linkIsDir)
          .sort((a, b) => a.name.localeCompare(b.name));
        setTreeChildren((prev) => ({ ...prev, [dirPath]: subdirs }));
      } catch {
        // 忽略无权限子目录
      }
    }
  };

  const visibleEntries = useMemo(() => {
    const list = showHidden ? entries : entries.filter((e) => !e.name.startsWith('.'));
    return [...list].sort((a, b) => {
      const aDir = a.kind === 'dir' || a.linkIsDir ? 0 : 1;
      const bDir = b.kind === 'dir' || b.linkIsDir ? 0 : 1;
      if (aDir !== bDir) return aDir - bDir;
      let cmp = 0;
      if (sortKey === 'name') cmp = a.name.localeCompare(b.name);
      else if (sortKey === 'size') cmp = a.size - b.size;
      else if (sortKey === 'kind') cmp = a.kind.localeCompare(b.kind);
      else if (sortKey === 'mtimeMs') cmp = a.mtimeMs - b.mtimeMs;
      else if (sortKey === 'permissions') cmp = a.permissions.localeCompare(b.permissions);
      else if (sortKey === 'owner') cmp = `${a.owner}:${a.group}`.localeCompare(`${b.owner}:${b.group}`);
      return sortAsc ? cmp : -cmp;
    });
  }, [entries, showHidden, sortKey, sortAsc]);

  const handleSort = (key: SortKey) => {
    if (sortKey === key) setSortAsc((v) => !v);
    else {
      setSortKey(key);
      setSortAsc(true);
    }
  };

  const handleRowClick = (entry: FileEntry, idx: number, e: React.MouseEvent) => {
    if (e.shiftKey && lastClickedIdxRef.current !== null) {
      const lo = Math.min(lastClickedIdxRef.current, idx);
      const hi = Math.max(lastClickedIdxRef.current, idx);
      setSelectedPaths(visibleEntries.slice(lo, hi + 1).map((x) => x.path));
    } else if (e.ctrlKey || e.metaKey) {
      setSelectedPaths((prev) =>
        prev.includes(entry.path) ? prev.filter((p) => p !== entry.path) : [...prev, entry.path],
      );
      lastClickedIdxRef.current = idx;
    } else {
      setSelectedPaths([entry.path]);
      lastClickedIdxRef.current = idx;
    }
  };

  const triggerDownloadEntries = async (targets: FileEntry[], destDir?: string) => {
    if (!connId || !connected) return;
    const files = targets.filter((e) => e.kind !== 'dir' && !e.linkIsDir);
    if (files.length === 0) {
      onAlert('提示', '请选择至少一个文件进行下载（暂不支持直接下载目录）。');
      return;
    }
    let dir = destDir || '';
    if (!dir) {
      const picked = await openDialog({
        directory: true,
        defaultPath: downloadDir || undefined,
        title: '选择下载保存目录',
      });
      if (!picked || typeof picked !== 'string') return;
      dir = picked;
    }
    const sep = dir.includes('\\') ? '\\' : '/';
    for (const f of files) {
      const localPath = `${dir.replace(/[\\/]+$/, '')}${sep}${f.name}`;
      const taskId = `dl-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`;
      await tshellApi.sftpDownload(connId, taskId, f.path, localPath).catch((err) => {
        onAlert('下载失败', String(err));
      });
    }
  };

  const handleUploadClick = async () => {
    if (!connId || !connected) return;
    const picked = await openDialog({ multiple: true, title: '选择要上传的文件' });
    if (!picked) return;
    const paths = Array.isArray(picked) ? picked : [picked];
    for (const localPath of paths) {
      const name = baseNameLocal(localPath);
      const remotePath = joinRemote(curPath, name);
      const taskId = `up-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`;
      await tshellApi.sftpUpload(connId, taskId, localPath, remotePath).catch((err) => {
        onAlert('上传失败', String(err));
      });
    }
  };

  const handleRowDoubleClick = (entry: FileEntry) => {
    if (entry.kind === 'dir' || entry.linkIsDir) {
      void loadDir(entry.path);
    } else if (entry.size >= 2 * 1024 * 1024) {
      onAlert('文件过大', '文件过大，请下载后编辑');
    } else {
      void handleOpenEditor(entry);
    }
  };

  const handleOpenEditor = async (entry: FileEntry) => {
    if (!connId) return;
    if (entry.size > 2 * 1024 * 1024) {
      onAlert('文件过大', '内置编辑器仅支持打开小于 2MB 的文本文件。');
      return;
    }
    try {
      const res = await tshellApi.sftpRead(connId, entry.path, 0, 2 * 1024 * 1024);
      const text = decoder.decode(new Uint8Array(res.data));
      setEditorState({ path: entry.path, content: text });
    } catch (err) {
      onAlert('打开文件失败', String(err));
    }
  };

  const handleCdInTerminal = async (targetDir: string) => {
    if (!activeSessionId) {
      onAlert('提示', '当前没有活动的终端会话。');
      return;
    }
    await tshellApi
      .shellWrite(activeSessionId, encoder.encode(`cd ${posixSingleQuote(targetDir)}\n`))
      .catch(() => {});
  };

  // chmod 位运算辅助
  const chmodVal = chmodTarget ? parseInt(chmodTarget.octal || '0', 8) || 0 : 0;
  const toggleChmodBit = (bit: number) => {
    if (!chmodTarget) return;
    const next = (chmodVal ^ bit) & 0o777;
    setChmodTarget({
      ...chmodTarget,
      octal: next.toString(8).padStart(3, '0'),
    });
  };

  const renderTreeNodes = (dirPath: string, depth: number): React.ReactNode => {
    const kids = (treeChildren[dirPath] ?? []).filter((e) => showHidden || !e.name.startsWith('.'));
    return kids.map((d) => {
      const isOpen = !!expandedDirs[d.path];
      return (
        <div key={d.path}>
          <div
            className={`fm-tree-row ${curPath === d.path ? 'active' : ''}`}
            style={{ paddingLeft: 6 + depth * 12 }}
            onClick={() => void loadDir(d.path)}
          >
            <span
              className="fm-tree-arrow"
              onClick={(e) => {
                e.stopPropagation();
                void toggleTreeDir(d.path);
              }}
            >
              {isOpen ? '▾' : '▸'}
            </span>
            <span className="m-cmd" title={d.path}>
              {d.name}
            </span>
          </div>
          {isOpen && renderTreeNodes(d.path, depth + 1)}
        </div>
      );
    });
  };

  if (!connId || !connected) {
    return <div className="bottom-placeholder">当前标签页未连接，连接节点后即可浏览远端文件</div>;
  }

  const connHistory = historyByConn[connId] ?? [];

  return (
    <div className={`fm-root ${dragHover ? 'drag-hover' : ''}`}>
      {/* 顶部路径与工具栏 */}
      <div className="fm-toolbar">
        <button className="mini-btn" onClick={() => void loadDir(parentOf(curPath))} title="上级目录">
          ↑ 上级
        </button>
        <button className="mini-btn" onClick={() => void loadDir(curPath, false)} disabled={loading}>
          {loading ? '刷新中...' : '刷新'}
        </button>

        <div className="fm-path-wrap">
          <input
            className="input-compact fm-path-input"
            value={pathInput}
            onChange={(e) => setPathInput(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') void loadDir(pathInput);
            }}
          />
          <div className="picker-anchor">
            <button
              className="mini-btn"
              onClick={(e) => {
                e.stopPropagation();
                setHistoryOpen((v) => !v);
              }}
            >
              历史 ▾
            </button>
            {historyOpen && (
              <div className="fm-history-menu" onClick={(e) => e.stopPropagation()}>
                {connHistory.length === 0 ? (
                  <div className="picker-empty">暂无历史</div>
                ) : (
                  connHistory.map((p) => (
                    <button
                      key={p}
                      onClick={() => {
                        setHistoryOpen(false);
                        void loadDir(p);
                      }}
                    >
                      {p}
                    </button>
                  ))
                )}
              </div>
            )}
          </div>
        </div>

        {sftpMode === 'fallback' && <span className="badge-warn">降级模式</span>}

        <button className="mini-btn" onClick={handleUploadClick}>
          上传
        </button>
        <button
          className="mini-btn"
          onClick={() => {
            const picked = visibleEntries.filter((e) => selectedPaths.includes(e.path));
            void triggerDownloadEntries(picked);
          }}
        >
          下载
        </button>
        <label className="cmd-chk">
          <input
            type="checkbox"
            checked={showHidden}
            onChange={(e) => setShowHidden(e.target.checked)}
          />
          隐藏文件
        </label>
      </div>

      {/* 主区域：左目录树 + 右文件列表 */}
      <div className="fm-main">
        <div className="fm-tree">
          <div
            className={`fm-tree-row ${curPath === '/' ? 'active' : ''}`}
            onClick={() => void loadDir('/')}
          >
            <span
              className="fm-tree-arrow"
              onClick={(e) => {
                e.stopPropagation();
                void toggleTreeDir('/');
              }}
            >
              {expandedDirs['/'] ? '▾' : '▸'}
            </span>
            <span>/</span>
          </div>
          {expandedDirs['/'] && renderTreeNodes('/', 1)}
          <div
            className={`fm-tree-row ${curPath === '/root' ? 'active' : ''}`}
            onClick={() => void loadDir('/root')}
          >
            <span
              className="fm-tree-arrow"
              onClick={(e) => {
                e.stopPropagation();
                void toggleTreeDir('/root');
              }}
            >
              {expandedDirs['/root'] ? '▾' : '▸'}
            </span>
            <span>/root</span>
          </div>
          {expandedDirs['/root'] && renderTreeNodes('/root', 1)}
        </div>

        <div
          className="fm-table-wrap"
          onContextMenu={(e) => {
            e.preventDefault();
            setCtxMenu({ entry: null, x: e.clientX, y: e.clientY });
          }}
        >
          <table className="fm-table tabular">
            <thead>
              <tr>
                <th onClick={() => handleSort('name')}>
                  文件名 {sortKey === 'name' ? (sortAsc ? '▴' : '▾') : ''}
                </th>
                <th style={{ width: 82 }} onClick={() => handleSort('size')}>
                  大小 {sortKey === 'size' ? (sortAsc ? '▴' : '▾') : ''}
                </th>
                <th style={{ width: 72 }} onClick={() => handleSort('kind')}>
                  类型 {sortKey === 'kind' ? (sortAsc ? '▴' : '▾') : ''}
                </th>
                <th style={{ width: 126 }} onClick={() => handleSort('mtimeMs')}>
                  修改时间 {sortKey === 'mtimeMs' ? (sortAsc ? '▴' : '▾') : ''}
                </th>
                <th style={{ width: 92 }} onClick={() => handleSort('permissions')}>
                  权限 {sortKey === 'permissions' ? (sortAsc ? '▴' : '▾') : ''}
                </th>
                <th style={{ width: 96 }} onClick={() => handleSort('owner')}>
                  用户/组 {sortKey === 'owner' ? (sortAsc ? '▴' : '▾') : ''}
                </th>
              </tr>
            </thead>
            <tbody>
              {visibleEntries.map((entry, idx) => {
                const selected = selectedPaths.includes(entry.path);
                const isDir = entry.kind === 'dir' || entry.linkIsDir;
                return (
                  <tr
                    key={entry.path}
                    className={selected ? 'selected' : ''}
                    onClick={(e) => handleRowClick(entry, idx, e)}
                    onDoubleClick={() => handleRowDoubleClick(entry)}
                    onContextMenu={(e) => {
                      e.preventDefault();
                      e.stopPropagation();
                      if (!selectedPaths.includes(entry.path)) {
                        setSelectedPaths([entry.path]);
                      }
                      setCtxMenu({ entry, x: e.clientX, y: e.clientY });
                    }}
                  >
                    <td className="m-cmd" title={entry.path}>
                      <span className="fm-icon">{isDir ? '📁' : entry.kind === 'symlink' ? '🔗' : '📄'}</span>
                      {entry.name}
                    </td>
                    <td>{isDir ? '--' : fmtSize(entry.size)}</td>
                    <td>{kindLabel(entry)}</td>
                    <td>{fmtTime(entry.mtimeMs)}</td>
                    <td style={{ fontFamily: 'Consolas, monospace' }}>{entry.permissions}</td>
                    <td className="m-cmd">
                      {entry.owner}:{entry.group}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      </div>

      {/* 底部传输队列 */}
      {transfers.length > 0 && (
        <div className="fm-queue tabular">
          {transfers.map((t) => {
            const pct = t.totalBytes > 0 ? Math.min(100, (t.transferredBytes / t.totalBytes) * 100) : 0;
            const fname = baseNameLocal(t.direction === 'upload' ? t.localPath : t.remotePath);
            return (
              <div key={t.taskId} className={`fm-q-row status-${t.status}`}>
                <span>{t.direction === 'upload' ? '↑' : '↓'}</span>
                <span className="fm-q-name" title={t.remotePath}>
                  {fname}
                </span>
                <div className="m-bar" style={{ width: 90, flex: 'none' }}>
                  <div
                    className={`m-fill ${t.status === 'failed' ? 'danger' : 'cpu'}`}
                    style={{ width: `${t.status === 'completed' ? 100 : pct}%` }}
                  />
                </div>
                <span className="fm-q-stat">
                  {t.status === 'completed'
                    ? `完成 (${fmtSize(t.totalBytes)})`
                    : t.status === 'cancelled'
                      ? '已取消'
                      : t.status === 'failed'
                        ? `失败: ${t.error || ''}`
                        : t.status === 'queued'
                          ? '排队中...'
                          : `${pct.toFixed(0)}% · ${fmtSize(t.speedBytesPerSec)}/s${
                              t.etaSeconds !== null ? ` · 剩${Math.ceil(t.etaSeconds)}s` : ''
                            }`}
                </span>
                {(t.status === 'running' || t.status === 'queued') && (
                  <button
                    className="mini-btn"
                    onClick={() => void tshellApi.transferCancel(t.taskId)}
                  >
                    取消
                  </button>
                )}
              </div>
            );
          })}
        </div>
      )}

      {/* 文件右键菜单 */}
      {ctxMenu && (
        <div
          className="cmd-ctx-menu"
          style={{ left: ctxMenu.x, top: ctxMenu.y }}
          onClick={(e) => e.stopPropagation()}
        >
          <button
            onClick={() => {
              setCtxMenu(null);
              onPrompt('新建文件夹', '输入文件夹名称...', '', async (name) => {
                if (!name.trim()) return;
                try {
                  await tshellApi.sftpMkdir(connId, joinRemote(curPath, name.trim()));
                  await loadDir(curPath, false);
                } catch (err) {
                  onAlert('新建失败', String(err));
                }
              });
            }}
          >
            新建文件夹
          </button>

          {ctxMenu.entry && (
            <>
              {ctxMenu.entry.kind !== 'dir' && !ctxMenu.entry.linkIsDir && (
                <>
                  <button
                    onClick={() => {
                      const target = ctxMenu.entry!;
                      setCtxMenu(null);
                      if (target.size >= 2 * 1024 * 1024) {
                        onAlert('文件过大', '文件过大，请下载后编辑');
                      } else {
                        void handleOpenEditor(target);
                      }
                    }}
                  >
                    用编辑器打开 (&lt;2MB)
                  </button>
                  <button
                    onClick={() => {
                      const target = ctxMenu.entry!;
                      setCtxMenu(null);
                      void triggerDownloadEntries([target]);
                    }}
                  >
                    下载...
                  </button>
                </>
              )}
              <button
                onClick={() => {
                  const target = ctxMenu.entry!;
                  setCtxMenu(null);
                  onPrompt('重命名', '输入新名称...', target.name, async (newName) => {
                    if (!newName.trim() || newName.trim() === target.name) return;
                    try {
                      await tshellApi.sftpRename(
                        connId,
                        target.path,
                        joinRemote(parentOf(target.path), newName.trim()),
                      );
                      await loadDir(curPath, false);
                    } catch (err) {
                      onAlert('重命名失败', String(err));
                    }
                  });
                }}
              >
                重命名
              </button>
              <button
                onClick={() => {
                  const target = ctxMenu.entry!;
                  setCtxMenu(null);
                  setChmodTarget({ entry: target, octal: target.modeOctal || '644' });
                }}
              >
                修改权限 (chmod)
              </button>
              <button
                onClick={async () => {
                  const p = ctxMenu.entry!.path;
                  setCtxMenu(null);
                  await writeText(p).catch(() => {});
                }}
              >
                复制路径
              </button>
              <button
                onClick={() => {
                  const target = ctxMenu.entry!;
                  const dir = target.kind === 'dir' || target.linkIsDir ? target.path : curPath;
                  setCtxMenu(null);
                  void handleCdInTerminal(dir);
                }}
              >
                在终端中 cd 到此目录
              </button>
              <button
                onClick={() => {
                  const target = ctxMenu.entry!;
                  const isDir = target.kind === 'dir';
                  setCtxMenu(null);
                  onConfirm(
                    '确认删除',
                    isDir
                      ? `确认递归删除整个目录「${target.path}」及其下所有文件？此操作不可撤销！`
                      : `确认删除文件「${target.path}」？`,
                    async () => {
                      try {
                        await tshellApi.sftpRemove(connId, target.path, isDir);
                        await loadDir(curPath, false);
                      } catch (err) {
                        onAlert('删除失败', String(err));
                      }
                    },
                  );
                }}
              >
                删除
              </button>
            </>
          )}
          {!ctxMenu.entry && (
            <button
              onClick={() => {
                setCtxMenu(null);
                void handleCdInTerminal(curPath);
              }}
            >
              在终端中 cd 到当前目录
            </button>
          )}
        </div>
      )}

      {/* Chmod 对话框（三组 rwx 勾选 + 八进制输入双向联动） */}
      {chmodTarget && (
        <div className="modal-overlay" onClick={() => setChmodTarget(null)}>
          <div className="modal-box" style={{ width: 360 }} onClick={(e) => e.stopPropagation()}>
            <div className="modal-title">修改权限 — {chmodTarget.entry.name}</div>
            <div className="modal-content">
              <div className="chmod-grid">
                {[
                  { label: '所有者', bits: [0o400, 0o200, 0o100] },
                  { label: '用户组', bits: [0o040, 0o020, 0o010] },
                  { label: '其他人', bits: [0o004, 0o002, 0o001] },
                ].map((row) => (
                  <div key={row.label} className="chmod-row">
                    <span className="chmod-lbl">{row.label}</span>
                    {(['读(r)', '写(w)', '执行(x)'] as const).map((txt, i) => (
                      <label key={txt} className="cmd-chk">
                        <input
                          type="checkbox"
                          checked={(chmodVal & row.bits[i]) !== 0}
                          onChange={() => toggleChmodBit(row.bits[i])}
                        />
                        {txt}
                      </label>
                    ))}
                  </div>
                ))}
              </div>
              <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                <span>八进制:</span>
                <input
                  className="input-compact tabular"
                  style={{ width: 80 }}
                  maxLength={4}
                  value={chmodTarget.octal}
                  onChange={(e) =>
                    setChmodTarget({
                      ...chmodTarget,
                      octal: e.target.value.replace(/[^0-7]/g, ''),
                    })
                  }
                />
              </div>
            </div>
            <div className="modal-footer">
              <button className="btn" onClick={() => setChmodTarget(null)}>
                取消
              </button>
              <button
                className="btn btn-primary"
                onClick={async () => {
                  const target = chmodTarget;
                  setChmodTarget(null);
                  try {
                    await tshellApi.sftpChmod(connId, target.entry.path, target.octal);
                    await loadDir(curPath, false);
                  } catch (err) {
                    onAlert('修改权限失败', String(err));
                  }
                }}
              >
                应用
              </button>
            </div>
          </div>
        </div>
      )}

      {/* CodeMirror 6 内置编辑器弹窗 */}
      {editorState && (
        <CodeEditorModal
          remotePath={editorState.path}
          initialContent={editorState.content}
          onSave={async (content) => {
            const bytes = Array.from(encoder.encode(content));
            await tshellApi.sftpWrite(connId, editorState.path, 0, bytes, true);
            await loadDir(curPath, false);
          }}
          onClose={() => setEditorState(null)}
        />
      )}
    </div>
  );
}
