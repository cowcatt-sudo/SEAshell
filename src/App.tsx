import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { writeText } from '@tauri-apps/plugin-clipboard-manager';
import {
  tshellApi,
  type AppSettings,
  type CmdItem,
  type CmdsBundle,
  type ConnStateEvent,
  type HostNodeDto,
  type NodeGroup,
  type TeleportStatusResponse,
} from './shared/tauri-api';
import { TerminalView } from './components/TerminalView';
import { MonitorPanel, type PingPoint } from './components/MonitorPanel';
import { BottomPanel, type SendTargetMode } from './components/BottomPanel';

interface TerminalTab {
  tabId: string;
  connId: string;
  nodeId: string;
  hostname: string;
  addr: string;
  publicIp: string;
  uuid: string;
  login: string;
  sessionId: string | null;
  state: 'connecting' | 'connected' | 'reconnecting' | 'disconnected';
  reconnectAttempt: number;
  reconnectSeq: number;
  error?: string;
}

type ModalState =
  | { kind: 'alert'; title: string; message: string }
  | { kind: 'confirm'; title: string; message: string; onConfirm: () => void }
  | {
      kind: 'prompt';
      title: string;
      placeholder: string;
      value: string;
      onSubmit: (val: string) => void;
    };

const BACKOFF_SECONDS = [2, 4, 8, 16, 32];
const DANGEROUS_CMD_RE = /\brm\s+-[^\n]*r[^\n]*f|\bmkfs\b|\bdd\s+if=|>\s*\/dev\/sd/i;
const encoder = new TextEncoder();

export function App() {
  const [tpStatus, setTpStatus] = useState<TeleportStatusResponse | null>(null);
  const [settings, setSettings] = useState<AppSettings | null>(null);
  const [nodes, setNodes] = useState<HostNodeDto[]>([]);
  const [groups, setGroups] = useState<NodeGroup[]>([]);
  const [cmdBundle, setCmdBundle] = useState<CmdsBundle>({ categories: [], items: [] });
  const [loadingNodes, setLoadingNodes] = useState(false);
  const [nowMs, setNowMs] = useState(() => Date.now());

  const [selectedLogin, setSelectedLogin] = useState('root');
  const [search, setSearch] = useState('');
  const [onlyStarred, setOnlyStarred] = useState(false);
  const [selectedLabel, setSelectedLabel] = useState<string | null>(null);
  const [labelsExpanded, setLabelsExpanded] = useState(false);

  const [tabs, setTabs] = useState<TerminalTab[]>([]);
  const [activeTabId, setActiveTabId] = useState<string | null>(null);
  const [modal, setModal] = useState<ModalState | null>(null);
  const [nodeCtx, setNodeCtx] = useState<{ node: HostNodeDto; x: number; y: number } | null>(null);

  // 延迟历史（最近 120 次，每 2 秒采样，同步喂给状态栏与监控柱状图）
  const [pingMs, setPingMs] = useState<number | null>(null);
  const [pingPoints, setPingPoints] = useState<PingPoint[]>([]);

  // 监控面板解析出的主 IP（供 M3 {ip} 变量替换）
  const [displayIpByConn, setDisplayIpByConn] = useState<Record<string, string>>({});
  // 批量发送时终端顶部 1.5s 提示条
  const [tabBanners, setTabBanners] = useState<Record<string, string>>({});

  // Ctrl+Shift+P 快捷命令速搜弹窗
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [paletteQuery, setPaletteQuery] = useState('');
  const [paletteIdx, setPaletteIdx] = useState(0);

  const reconnectTimers = useRef<Record<string, number>>({});
  const tabsRef = useRef<TerminalTab[]>([]);
  const tpStatusRef = useRef<TeleportStatusResponse | null>(null);
  const settingsRef = useRef<AppSettings | null>(null);

  tabsRef.current = tabs;
  tpStatusRef.current = tpStatus;
  settingsRef.current = settings;

  // 每 30 秒刷新当前时间用于证书剩余有效期提示
  useEffect(() => {
    const id = window.setInterval(() => setNowMs(Date.now()), 30_000);
    return () => window.clearInterval(id);
  }, []);

  // 点击空白处关闭节点右键菜单
  useEffect(() => {
    if (!nodeCtx) return;
    const close = () => setNodeCtx(null);
    window.addEventListener('click', close);
    return () => window.removeEventListener('click', close);
  }, [nodeCtx]);

  // 全局 Ctrl+Shift+P 打开命令速搜
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.ctrlKey && e.shiftKey && e.key.toLowerCase() === 'p') {
        e.preventDefault();
        setPaletteOpen(true);
        setPaletteQuery('');
        setPaletteIdx(0);
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);

  const refreshStatusAndNodes = useCallback(async (forceNodes = false) => {
    setLoadingNodes(true);
    try {
      const [st, cfg, cmds] = await Promise.all([
        tshellApi.teleportStatus(),
        tshellApi.settingsGet(),
        tshellApi.cmdsList(),
      ]);
      setTpStatus(st);
      setSettings(cfg);
      setCmdBundle(cmds);

      if (st.active?.logins?.length) {
        setSelectedLogin((prev) =>
          st.active!.logins.includes(prev)
            ? prev
            : st.active!.logins.includes('root')
              ? 'root'
              : st.active!.logins[0],
        );
      }

      if (st.loggedIn) {
        const res = await tshellApi.nodesList(forceNodes);
        setNodes(res.nodes);
        setGroups(res.groups);
      }
    } catch (err) {
      console.error('初始化失败:', err);
    } finally {
      setLoadingNodes(false);
    }
  }, []);

  useEffect(() => {
    refreshStatusAndNodes(false);
  }, [refreshStatusAndNodes]);

  const handleLogin = useCallback(async () => {
    await tshellApi.teleportLogin();
    const poll = window.setInterval(async () => {
      const st = await tshellApi.teleportStatus();
      if (st.loggedIn) {
        window.clearInterval(poll);
        refreshStatusAndNodes(true);
      }
    }, 2000);
    window.setTimeout(() => window.clearInterval(poll), 120_000);
  }, [refreshStatusAndNodes]);

  // 指数退避重连（不依赖 tpStatus/settings 闭包）
  const scheduleReconnect = useCallback((connId: string) => {
    const targetTab = tabsRef.current.find((t) => t.connId === connId);
    const activeProfile = tpStatusRef.current?.active;
    if (!targetTab || !activeProfile) return;

    const attempt = targetTab.reconnectAttempt + 1;
    if (attempt > BACKOFF_SECONDS.length) {
      setTabs((prev) =>
        prev.map((t) =>
          t.connId === connId
            ? { ...t, state: 'disconnected', error: '已达到最大重连次数 (5 次)' }
            : t,
        ),
      );
      return;
    }

    const waitSec = BACKOFF_SECONDS[attempt - 1];
    setTabs((prev) =>
      prev.map((t) =>
        t.connId === connId
          ? {
              ...t,
              state: 'reconnecting',
              reconnectAttempt: attempt,
              error: `${waitSec}s 后第 ${attempt}/5 次重连...`,
            }
          : t,
      ),
    );

    if (reconnectTimers.current[connId]) {
      window.clearTimeout(reconnectTimers.current[connId]);
    }

    reconnectTimers.current[connId] = window.setTimeout(async () => {
      delete reconnectTimers.current[connId];
      const currentTab = tabsRef.current.find((t) => t.connId === connId);
      const st = tpStatusRef.current;
      const cfg = settingsRef.current;
      if (!currentTab || !st?.active) return;

      try {
        await tshellApi.connect({
          connId,
          kind: 'teleport',
          tshPath: cfg?.tshPath || undefined,
          cluster: st.active.cluster,
          proxy: st.proxyHost || st.active.cluster,
          teleportUser: st.active.username,
          login: currentTab.login,
          hostname: currentTab.hostname,
          extraPrincipals: currentTab.uuid ? [currentTab.uuid] : [],
        });
        setTabs((prev) =>
          prev.map((t) =>
            t.connId === connId
              ? {
                  ...t,
                  state: 'connected',
                  reconnectAttempt: 0,
                  reconnectSeq: t.reconnectSeq + 1,
                  error: undefined,
                }
              : t,
          ),
        );
      } catch (err) {
        const msg = String(err);
        if (msg.includes('[cert_expired]')) {
          setTabs((prev) =>
            prev.map((t) =>
              t.connId === connId
                ? { ...t, state: 'disconnected', reconnectAttempt: 0, error: '证书已过期，请续期' }
                : t,
            ),
          );
          void refreshStatusAndNodes(false);
          setModal({
            kind: 'confirm',
            title: 'Teleport 证书已过期',
            message: '当前 Teleport 证书已过期，重连已停止。是否立即拉起浏览器重新登录续期？',
            onConfirm: () => {
              setModal(null);
              void handleLogin();
            },
          });
        } else if (
          msg.includes('[access_denied]') ||
          msg.includes('[host_key_rejected]')
        ) {
          setTabs((prev) =>
            prev.map((t) =>
              t.connId === connId ? { ...t, state: 'disconnected', error: msg } : t,
            ),
          );
        } else {
          scheduleReconnect(connId);
        }
      }
    }, waitSec * 1000);
  }, [handleLogin, refreshStatusAndNodes]);

  // 监听已建立连接的意外断开事件
  useEffect(() => {
    let unlisten: (() => void) | null = null;

    tshellApi
      .onConnState((ev: ConnStateEvent) => {
        setTabs((prev) =>
          prev.map((t) =>
            t.connId === ev.connId ? { ...t, state: ev.state, error: ev.error } : t,
          ),
        );

        if (ev.state === 'disconnected' && ev.errorKind === 'network') {
          scheduleReconnect(ev.connId);
        }
      })
      .then((fn) => {
        unlisten = fn;
      });

    return () => {
      unlisten?.();
      Object.values(reconnectTimers.current).forEach((id) => window.clearTimeout(id));
      reconnectTimers.current = {};
    };
  }, [scheduleReconnect]);

  const activeTab = useMemo(
    () => tabs.find((t) => t.tabId === activeTabId) ?? null,
    [tabs, activeTabId],
  );

  // 每 2 秒对当前激活标签页执行一次 ping（超时 3s 算丢包，保留最近 120 次）
  useEffect(() => {
    setPingMs(null);
    setPingPoints([]);
    if (!activeTab || activeTab.state !== 'connected') return;

    let cancelled = false;
    const connId = activeTab.connId;
    let timerId: number | null = null;

    const runPing = async () => {
      if (cancelled) return;
      try {
        const res = await tshellApi.ping(connId);
        if (!cancelled) {
          setPingMs(res.elapsedMs);
          setPingPoints((prev) => [...prev.slice(-119), { ms: res.elapsedMs }]);
        }
      } catch {
        if (!cancelled) {
          setPingPoints((prev) => [...prev.slice(-119), { ms: null }]);
        }
      }
      if (!cancelled) {
        timerId = window.setTimeout(runPing, 2000);
      }
    };

    void runPing();
    return () => {
      cancelled = true;
      if (timerId !== null) window.clearTimeout(timerId);
    };
  }, [activeTab?.connId, activeTab?.state]);

  const pingLossCount = useMemo(
    () => pingPoints.filter((p) => p.ms === null).length,
    [pingPoints],
  );

  const activeNode = useMemo(
    () => (activeTab ? nodes.find((n) => n.id === activeTab.nodeId) ?? null : null),
    [activeTab, nodes],
  );

  const handleDisplayIpChange = useCallback((connId: string, ip: string) => {
    setDisplayIpByConn((prev) => (prev[connId] === ip ? prev : { ...prev, [connId]: ip }));
  }, []);

  const handleSessionReady = useCallback((tabId: string, sid: string) => {
    setTabs((prev) =>
      prev.map((t) => (t.tabId === tabId ? { ...t, sessionId: sid } : t)),
    );
  }, []);

  const handleOpenPalette = useCallback(() => {
    setPaletteOpen(true);
    setPaletteQuery('');
    setPaletteIdx(0);
  }, []);

  const handlePromptModal = useCallback(
    (title: string, placeholder: string, initial: string, cb: (val: string) => void) => {
      setModal({
        kind: 'prompt',
        title,
        placeholder,
        value: initial,
        onSubmit: (v) => {
          setModal(null);
          cb(v);
        },
      });
    },
    [],
  );

  const handleConfirmModal = useCallback(
    (title: string, message: string, cb: () => void) => {
      setModal({
        kind: 'confirm',
        title,
        message,
        onConfirm: () => {
          setModal(null);
          cb();
        },
      });
    },
    [],
  );

  const handleAlertModal = useCallback((title: string, message: string) => {
    setModal({ kind: 'alert', title, message });
  }, []);

  const openNodeTab = async (node: HostNodeDto) => {
    if (!tpStatus?.loggedIn || !tpStatus.active) {
      setModal({
        kind: 'alert',
        title: 'Teleport 未登录',
        message: '当前 Teleport 证书未登录或已过期，请先点击顶部状态栏进行登录。',
      });
      return;
    }

    const login = node.lastLogin || selectedLogin || 'root';
    const connId = `conn:${node.id}:${login}`;
    const tabId = `tab:${Date.now()}:${Math.random().toString(36).slice(2, 6)}`;

    const existingTab = tabsRef.current.find(
      (t) => t.connId === connId && t.state !== 'disconnected',
    );

    const newTab: TerminalTab = {
      tabId,
      connId,
      nodeId: node.id,
      hostname: node.hostname,
      addr: node.addr,
      publicIp: node.publicIp,
      uuid: node.uuid,
      login,
      sessionId: null,
      state: existingTab ? existingTab.state : 'connecting',
      reconnectAttempt: 0,
      reconnectSeq: 0,
    };

    setTabs((prev) => [...prev, newTab]);
    setActiveTabId(tabId);
    tshellApi.nodesSetLastLogin(node.id, login).catch(() => {});

    if (existingTab) return;

    try {
      await tshellApi.connect({
        connId,
        kind: 'teleport',
        tshPath: settings?.tshPath || undefined,
        cluster: tpStatus.active.cluster,
        proxy: tpStatus.proxyHost || tpStatus.active.cluster,
        teleportUser: tpStatus.active.username,
        login,
        hostname: node.hostname,
        extraPrincipals: node.uuid ? [node.uuid] : [],
      });
      setTabs((prev) =>
        prev.map((t) =>
          t.connId === connId ? { ...t, state: 'connected', error: undefined } : t,
        ),
      );
    } catch (err) {
      const msg = String(err);
      setTabs((prev) =>
        prev.map((t) =>
          t.connId === connId ? { ...t, state: 'disconnected', error: msg } : t,
        ),
      );
      if (msg.includes('[cert_expired]')) {
        void refreshStatusAndNodes(false);
        setModal({
          kind: 'confirm',
          title: 'Teleport 证书已过期',
          message: '当前 Teleport 证书已过期，是否立即拉起浏览器重新登录续期？',
          onConfirm: () => {
            setModal(null);
            void handleLogin();
          },
        });
      } else if (msg.includes('[access_denied]')) {
        setModal({
          kind: 'alert',
          title: '登录权限不足',
          message: `当前用户 (${login}) 无权登录 ${node.hostname}，请在顶部切换登录用户后重试。`,
        });
      }
    }
  };

  const doCloseTab = async (tab: TerminalTab) => {
    const remaining = tabsRef.current.filter((t) => t.tabId !== tab.tabId);
    setTabs(remaining);
    if (activeTabId === tab.tabId) {
      setActiveTabId(remaining[remaining.length - 1]?.tabId ?? null);
    }
    const stillUsesConn = remaining.some((t) => t.connId === tab.connId);
    if (!stillUsesConn) {
      if (reconnectTimers.current[tab.connId]) {
        window.clearTimeout(reconnectTimers.current[tab.connId]);
        delete reconnectTimers.current[tab.connId];
      }
      await tshellApi.disconnect(tab.connId).catch(() => {});
    }
  };

  const requestCloseTab = (tab: TerminalTab) => {
    if (tab.state === 'connected') {
      setModal({
        kind: 'confirm',
        title: '确认关闭终端',
        message: `确认关闭终端「${tab.login}@${tab.hostname}」？`,
        onConfirm: () => {
          setModal(null);
          void doCloseTab(tab);
        },
      });
      return;
    }
    void doCloseTab(tab);
  };

  // M3 发送快捷命令（含变量替换、危险命令强制确认、多会话 1.5s 提示条）
  const dispatchCommandToTabs = useCallback(
    (
      item: { name: string; content: string; autoEnter: boolean; confirm: boolean },
      mode: SendTargetMode,
      selectedTabIds: string[],
    ) => {
      const connectedReady = tabsRef.current.filter(
        (t) => t.state === 'connected' && t.sessionId,
      );

      let targets: TerminalTab[] = [];
      if (mode === 'current') {
        const cur = connectedReady.find((t) => t.tabId === activeTabId);
        if (cur) targets = [cur];
      } else if (mode === 'all') {
        targets = connectedReady;
      } else {
        targets = connectedReady.filter((t) => selectedTabIds.includes(t.tabId));
      }

      if (targets.length === 0) {
        setModal({
          kind: 'alert',
          title: '无法发送命令',
          message: '当前没有可用的已连接终端会话。',
        });
        return;
      }

      const renderForTab = (t: TerminalTab) => {
        const ip = displayIpByConn[t.connId] || t.publicIp || t.addr || '';
        return item.content
          .replace(/\{ip\}/g, ip)
          .replace(/\{hostname\}/g, t.hostname)
          .replace(/\{user\}/g, t.login)
          .replace(/\{uuid\}/g, t.uuid);
      };

      const executeSend = async () => {
        const isBatch = targets.length > 1;
        for (const t of targets) {
          if (!t.sessionId) continue;
          const payload = renderForTab(t) + (item.autoEnter ? '\n' : '');
          await tshellApi.shellWrite(t.sessionId, encoder.encode(payload)).catch(() => {});
          if (isBatch) {
            setTabBanners((prev) => ({
              ...prev,
              [t.tabId]: `批量命令已发送：${item.name}`,
            }));
            window.setTimeout(() => {
              setTabBanners((prev) => {
                const copy = { ...prev };
                delete copy[t.tabId];
                return copy;
              });
            }, 1500);
          }
        }
      };

      const isDangerous = DANGEROUS_CMD_RE.test(item.content);
      if (item.confirm || isDangerous) {
        const preview = renderForTab(targets[0]);
        setModal({
          kind: 'confirm',
          title: isDangerous ? '危险命令二次确认' : '确认发送命令',
          message: `将向 ${targets.length} 个会话发送「${item.name}」：\n${preview}`,
          onConfirm: () => {
            setModal(null);
            void executeSend();
          },
        });
        return;
      }

      void executeSend();
    },
    [activeTabId, displayIpByConn],
  );

  const handleToggleStar = async (node: HostNodeDto, e: React.MouseEvent) => {
    e.stopPropagation();
    const next = !node.starred;
    setNodes((prev) => prev.map((n) => (n.id === node.id ? { ...n, starred: next } : n)));
    await tshellApi.nodesToggleStar(node.id, next).catch(() => {});
  };

  const handleCreateGroup = () => {
    setModal({
      kind: 'prompt',
      title: '新建节点分组',
      placeholder: '输入分组名称...',
      value: '',
      onSubmit: async (name) => {
        setModal(null);
        if (!name.trim()) return;
        const g = await tshellApi.groupsCreate(name.trim());
        setGroups((prev) => [...prev, g]);
      },
    });
  };

  const certBadge = useMemo(() => {
    if (!tpStatus?.loggedIn || !tpStatus.active) {
      return {
        level: 'err' as const,
        clickable: true,
        text: 'Teleport 未登录 / 已过期，点击登录',
      };
    }
    const expMs = Date.parse(tpStatus.active.valid_until);
    const remainMin = Number.isNaN(expMs) ? 999 : Math.floor((expMs - nowMs) / 60_000);
    if (remainMin <= 0) {
      return {
        level: 'err' as const,
        clickable: true,
        text: 'Teleport 证书已过期，点击续期',
      };
    }
    if (remainMin <= 30) {
      return {
        level: 'warn' as const,
        clickable: true,
        text: `即将过期 (剩 ${remainMin} 分钟)，点击续期`,
      };
    }
    const hhmm = new Date(expMs).toTimeString().slice(0, 5);
    return {
      level: 'ok' as const,
      clickable: false,
      text: `${tpStatus.active.username}@${tpStatus.active.cluster} (至 ${hhmm})`,
    };
  }, [tpStatus, nowMs]);

  const labelOptions = useMemo(() => {
    const counts = new Map<string, number>();
    for (const n of nodes) {
      for (const [k, v] of Object.entries(n.labels)) {
        if (['env', 'role', 'region', 'project'].includes(k)) {
          const kv = `${k}=${v}`;
          counts.set(kv, (counts.get(kv) ?? 0) + 1);
        }
      }
    }
    return [...counts.entries()]
      .sort((a, b) => b[1] - a[1])
      .slice(0, 14)
      .map(([kv]) => kv);
  }, [nodes]);

  const filteredNodes = useMemo(() => {
    const q = search.trim().toLowerCase();
    return nodes.filter((n) => {
      if (onlyStarred && !n.starred) return false;
      if (selectedLabel) {
        const [lk, lv] = selectedLabel.split('=');
        if (n.labels[lk] !== lv) return false;
      }
      if (!q) return true;
      if (n.hostname.toLowerCase().includes(q)) return true;
      if (n.publicIp.toLowerCase().includes(q)) return true;
      if (n.addr.toLowerCase().includes(q)) return true;
      if (n.allIps.some((ip) => ip.toLowerCase().includes(q))) return true;
      return Object.entries(n.labels).some(
        ([k, v]) => k.toLowerCase().includes(q) || v.toLowerCase().includes(q),
      );
    });
  }, [nodes, search, onlyStarred, selectedLabel]);

  const groupedNodes = useMemo(() => {
    const map = new Map<string, HostNodeDto[]>();
    for (const g of groups) map.set(g.id, []);
    const ungrouped: HostNodeDto[] = [];
    for (const n of filteredNodes) {
      if (n.groupId && map.has(n.groupId)) {
        map.get(n.groupId)!.push(n);
      } else {
        ungrouped.push(n);
      }
    }
    return { map, ungrouped };
  }, [filteredNodes, groups]);

  // Ctrl+Shift+P 过滤结果
  const paletteItems = useMemo(() => {
    const q = paletteQuery.trim().toLowerCase();
    return cmdBundle.items.filter(
      (i) =>
        i.content.trim().length > 0 &&
        (!q || i.name.toLowerCase().includes(q) || i.content.toLowerCase().includes(q)),
    );
  }, [cmdBundle.items, paletteQuery]);

  const runPaletteItem = (item: CmdItem) => {
    setPaletteOpen(false);
    dispatchCommandToTabs(item, 'current', []);
  };

  const renderNodeRow = (n: HostNodeDto) => {
    const primaryIpLabel = n.publicIp
      ? n.sshPort && n.sshPort !== 22
        ? `${n.publicIp}:${n.sshPort}`
        : n.publicIp
      : '';
    const extraIps = n.allIps.filter((x) => x !== n.publicIp);
    const fullIpLine = [primaryIpLabel, ...extraIps].filter(Boolean).join(' · ');
    const tooltipLines = [
      `双击打开终端 — ${n.hostname}`,
      `主 IP: ${primaryIpLabel || n.addr || 'Tunnel'}`,
      ...(n.allIps.length > 0 ? ['绑定 IP 段:', ...n.allIps.map((x) => `  ${x}`)] : []),
    ];

    const handleRowMouseEnter = (e: React.MouseEvent<HTMLDivElement>) => {
      const wrap = e.currentTarget.querySelector<HTMLDivElement>('.node-ip-wrap');
      const span = e.currentTarget.querySelector<HTMLSpanElement>('.node-ip-text');
      if (!wrap || !span) return;
      const overflow = span.scrollWidth - wrap.clientWidth;
      if (overflow > 2) {
        const scrollSec = Math.max(1.5, overflow / 40);
        const totalSec = scrollSec + 1.0;
        span.style.setProperty('--marquee-dx', `-${overflow}px`);
        span.style.setProperty('--marquee-dur', `${totalSec.toFixed(2)}s`);
        span.classList.add('marquee-active');
      } else {
        span.classList.remove('marquee-active');
      }
    };

    const handleRowMouseLeave = (e: React.MouseEvent<HTMLDivElement>) => {
      const span = e.currentTarget.querySelector<HTMLSpanElement>('.node-ip-text');
      if (!span) return;
      span.classList.remove('marquee-active');
      span.style.removeProperty('--marquee-dx');
      span.style.removeProperty('--marquee-dur');
    };

    return (
      <div
        key={n.id}
        className="node-row"
        onDoubleClick={() => openNodeTab(n)}
        onMouseEnter={handleRowMouseEnter}
        onMouseLeave={handleRowMouseLeave}
        onContextMenu={(e) => {
          e.preventDefault();
          setNodeCtx({ node: n, x: e.clientX, y: e.clientY });
        }}
        title={tooltipLines.join('\n')}
      >
        <button
          className={`star-btn ${n.starred ? 'starred' : ''}`}
          onClick={(e) => handleToggleStar(n, e)}
          title={n.starred ? '取消星标' : '加星标'}
        >
          ★
        </button>
        <span className="node-name">{n.hostname}</span>
        <div className="node-ip-wrap">
          {fullIpLine && <span className="node-ip-text">{fullIpLine}</span>}
        </div>
        {n.isNew && <span className="badge-new">NEW</span>}
        {n.labels.region && <span className="badge-tag">{n.labels.region}</span>}
        <button
          className="connect-inline-btn"
          onClick={(e) => {
            e.stopPropagation();
            void openNodeTab(n);
          }}
        >
          连接
        </button>
      </div>
    );
  };

  const connectedTabSummaries = useMemo(
    () =>
      tabs
        .filter((t) => t.state === 'connected')
        .map((t) => ({ tabId: t.tabId, label: `${t.login}@${t.hostname}`, connected: true })),
    [tabs],
  );

  return (
    <div className="app-shell">
      {/* 顶部工具栏 */}
      <header className="topbar">
        <div className="topbar-group">
          <span
            className={`status-pill ${certBadge.level !== 'ok' ? certBadge.level : ''} ${certBadge.clickable ? 'clickable' : ''}`}
            onClick={certBadge.clickable ? handleLogin : undefined}
          >
            <span className={`dot ${certBadge.level}`} />
            {certBadge.text}
          </span>
          <button
            className="btn"
            disabled={loadingNodes}
            onClick={() => refreshStatusAndNodes(true)}
          >
            {loadingNodes ? '刷新中...' : `刷新节点 (${nodes.length})`}
          </button>
          <button className="btn" onClick={handleCreateGroup}>
            + 分组
          </button>
        </div>

        <div className="topbar-group">
          <label style={{ color: 'var(--text-muted)' }}>登录用户:</label>
          <select
            className="select-compact"
            value={selectedLogin}
            onChange={(e) => setSelectedLogin(e.target.value)}
          >
            {(tpStatus?.active?.logins?.length ? tpStatus.active.logins : ['root']).map(
              (u) => (
                <option key={u} value={u}>
                  {u}
                </option>
              ),
            )}
          </select>
        </div>
      </header>

      {/* 主体：左节点树 + 中（终端 + 底部命令/文件） + 右系统监控 */}
      <div className="main-body">
        <aside className="sidebar">
          <div className="sidebar-controls">
            <div className="filter-row">
              <input
                className="input-compact"
                placeholder="搜索节点名 / IP / IP段 / 标签..."
                value={search}
                onChange={(e) => setSearch(e.target.value)}
              />
              <button
                className={`btn ${onlyStarred ? 'btn-primary' : ''}`}
                onClick={() => setOnlyStarred((v) => !v)}
                title="仅显示星标节点"
              >
                ★
              </button>
            </div>
            {labelOptions.length > 0 && !search.trim() && (
              <div className="label-chips">
                {(labelsExpanded ? labelOptions : labelOptions.slice(0, 8)).map((kv) => (
                  <span
                    key={kv}
                    className={`chip ${selectedLabel === kv ? 'active' : ''}`}
                    onClick={() => setSelectedLabel((cur) => (cur === kv ? null : kv))}
                  >
                    {kv}
                  </span>
                ))}
                {labelOptions.length > 8 && (
                  <span className="chip" onClick={() => setLabelsExpanded((v) => !v)}>
                    {labelsExpanded ? '收起 ▴' : '更多 ▾'}
                  </span>
                )}
              </div>
            )}
          </div>

          <div className="node-list">
            {groups.map((g) => {
              const items = groupedNodes.map.get(g.id) ?? [];
              return (
                <div key={g.id}>
                  <div className="group-header">
                    <span>
                      ▸ {g.name} ({items.length})
                    </span>
                  </div>
                  {items.map(renderNodeRow)}
                </div>
              );
            })}

            <div>
              <div className="group-header">
                <span>全部 / 未分组 ({groupedNodes.ungrouped.length})</span>
              </div>
              {groupedNodes.ungrouped.map(renderNodeRow)}
            </div>
          </div>
        </aside>

        {/* 中间区：上多标签终端 + 下快捷命令/文件面板 */}
        <section className="terminal-area">
          <div className="tabs-bar">
            {tabs.map((tab) => (
              <div
                key={tab.tabId}
                className={`tab-item ${tab.tabId === activeTabId ? 'active' : ''}`}
                onClick={() => setActiveTabId(tab.tabId)}
                title={`${tab.login}@${tab.hostname}\nIP: ${tab.publicIp || tab.addr || 'Tunnel'}\nUUID: ${tab.uuid || '-'}`}
              >
                <span
                  className={`dot ${
                    tab.state === 'connected'
                      ? 'ok'
                      : tab.state === 'connecting' || tab.state === 'reconnecting'
                        ? 'warn'
                        : 'err'
                  }`}
                />
                <span>
                  {tab.login}@{tab.hostname}
                </span>
                <button
                  className="tab-close"
                  onClick={(e) => {
                    e.stopPropagation();
                    requestCloseTab(tab);
                  }}
                >
                  ×
                </button>
              </div>
            ))}
          </div>

          <div className="terminal-host">
            {tabs.length === 0 ? (
              <div className="empty-state">双击左侧 Teleport 节点或点击行末「连接」打开 SSH 终端</div>
            ) : (
              tabs.map((tab) => (
                <TerminalView
                  key={tab.tabId}
                  tabId={tab.tabId}
                  connId={tab.connId}
                  active={tab.tabId === activeTabId}
                  connected={tab.state === 'connected'}
                  reconnectSeq={tab.reconnectSeq}
                  fontFamily={settings?.fontFamily || 'JetBrains Mono, Consolas, monospace'}
                  fontSize={settings?.fontSize || 13}
                  scrollback={settings?.scrollbackLines || 10_000}
                  bannerText={tabBanners[tab.tabId] ?? null}
                  onSessionReady={handleSessionReady}
                  onOpenCommandPalette={handleOpenPalette}
                />
              ))
            )}
          </div>

          <BottomPanel
            bundle={cmdBundle}
            onBundleChange={setCmdBundle}
            connectedTabs={connectedTabSummaries}
            activeConnId={activeTab?.connId ?? null}
            activeConnected={activeTab?.state === 'connected'}
            activeSessionId={activeTab?.sessionId ?? null}
            onSendCommand={dispatchCommandToTabs}
            onPrompt={handlePromptModal}
            onConfirm={handleConfirmModal}
            onAlert={handleAlertModal}
          />
        </section>

        {/* M2 右侧 FinalShell 风格监控面板 */}
        <MonitorPanel
          connId={activeTab?.connId ?? null}
          connected={activeTab?.state === 'connected'}
          node={activeNode}
          pingMs={pingMs}
          pingPoints={pingPoints}
          onDisplayIpChange={handleDisplayIpChange}
        />
      </div>

      {/* 底部状态栏 */}
      <footer className="statusbar">
        <div>
          {activeTab
            ? `${activeTab.login}@${activeTab.hostname} — ${
                activeTab.state === 'connected'
                  ? '已连接'
                  : activeTab.state === 'reconnecting'
                    ? activeTab.error || '正在重连...'
                    : activeTab.state === 'connecting'
                      ? '正在连接...'
                      : activeTab.error || '已断开'
              }`
            : '就绪'}
        </div>
        <div className="statusbar-right">
          <span>
            延迟: {pingMs !== null ? `${pingMs} ms` : '--'}
            {pingLossCount > 0 ? ` (丢包 ${pingLossCount}/${pingPoints.length})` : ''}
          </span>
          <span>
            节点: {filteredNodes.length}/{nodes.length}
          </span>
          <span>选中即复制 · 右键粘贴 · Ctrl+Shift+F 搜索 · Ctrl+Shift+P 快捷命令</span>
        </div>
      </footer>

      {/* 节点右键菜单 */}
      {nodeCtx && (
        <div
          className="cmd-ctx-menu"
          style={{ left: nodeCtx.x, top: nodeCtx.y }}
          onClick={(e) => e.stopPropagation()}
        >
          <button
            onClick={() => {
              const target = nodeCtx.node;
              setNodeCtx(null);
              void openNodeTab(target);
            }}
          >
            连接终端
          </button>
          <button
            onClick={async () => {
              const ip = nodeCtx.node.publicIp || nodeCtx.node.addr || '';
              setNodeCtx(null);
              if (ip) await writeText(ip).catch(() => {});
            }}
          >
            复制 IP ({nodeCtx.node.publicIp || nodeCtx.node.addr || '无'})
          </button>
        </div>
      )}

      {/* Ctrl+Shift+P 命令速搜面板 */}
      {paletteOpen && (
        <div className="modal-overlay" onClick={() => setPaletteOpen(false)}>
          <div className="palette-box" onClick={(e) => e.stopPropagation()}>
            <input
              className="palette-input"
              autoFocus
              placeholder="输入命令名称模糊搜索，回车发送到当前会话 (Esc 关闭)..."
              value={paletteQuery}
              onChange={(e) => {
                setPaletteQuery(e.target.value);
                setPaletteIdx(0);
              }}
              onKeyDown={(e) => {
                if (e.key === 'Escape') setPaletteOpen(false);
                else if (e.key === 'ArrowDown') {
                  e.preventDefault();
                  setPaletteIdx((i) => Math.min(paletteItems.length - 1, i + 1));
                } else if (e.key === 'ArrowUp') {
                  e.preventDefault();
                  setPaletteIdx((i) => Math.max(0, i - 1));
                } else if (e.key === 'Enter' && paletteItems[paletteIdx]) {
                  e.preventDefault();
                  runPaletteItem(paletteItems[paletteIdx]);
                }
              }}
            />
            <div className="palette-list">
              {paletteItems.length === 0 ? (
                <div className="picker-empty">没有匹配的非空快捷命令</div>
              ) : (
                paletteItems.map((item, idx) => (
                  <div
                    key={item.id}
                    className={`palette-row ${idx === paletteIdx ? 'active' : ''}`}
                    onClick={() => runPaletteItem(item)}
                  >
                    <span>{item.name}</span>
                    <span className="palette-preview">{item.content.replace(/\n/g, ' ; ')}</span>
                  </div>
                ))
              )}
            </div>
          </div>
        </div>
      )}

      {/* 应用内受控弹窗 */}
      {modal && (
        <div className="modal-overlay" onClick={() => setModal(null)}>
          <div className="modal-box" onClick={(e) => e.stopPropagation()}>
            <div className="modal-title">{modal.title}</div>
            <div className="modal-content">
              {modal.kind === 'prompt' ? (
                <input
                  className="input-compact"
                  autoFocus
                  placeholder={modal.placeholder}
                  value={modal.value}
                  onChange={(e) => setModal({ ...modal, value: e.target.value })}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter') modal.onSubmit(modal.value);
                    if (e.key === 'Escape') setModal(null);
                  }}
                />
              ) : (
                <div style={{ whiteSpace: 'pre-wrap' }}>{modal.message}</div>
              )}
            </div>
            <div className="modal-footer">
              {modal.kind !== 'alert' && (
                <button className="btn" onClick={() => setModal(null)}>
                  取消
                </button>
              )}
              <button
                className="btn btn-primary"
                onClick={() => {
                  if (modal.kind === 'alert') setModal(null);
                  else if (modal.kind === 'confirm') modal.onConfirm();
                  else modal.onSubmit(modal.value);
                }}
              >
                确定
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
