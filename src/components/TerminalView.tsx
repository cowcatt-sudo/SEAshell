import { useEffect, useRef, useState } from 'react';
import { readText, writeText } from '@tauri-apps/plugin-clipboard-manager';
import { Terminal } from '@xterm/xterm';
import { FitAddon } from '@xterm/addon-fit';
import { SearchAddon } from '@xterm/addon-search';
import { WebglAddon } from '@xterm/addon-webgl';
import '@xterm/xterm/css/xterm.css';
import { tshellApi } from '../shared/tauri-api';

interface TerminalViewProps {
  tabId: string;
  connId: string;
  active: boolean;
  connected: boolean;
  reconnectSeq: number;
  fontFamily: string;
  fontSize: number;
  scrollback: number;
  bannerText?: string | null;
  onSessionReady?: (tabId: string, sessionId: string) => void;
  onOpenCommandPalette?: () => void;
}

const encoder = new TextEncoder();

export function TerminalView({
  tabId,
  connId,
  active,
  connected,
  reconnectSeq,
  fontFamily,
  fontSize,
  scrollback,
  bannerText,
  onSessionReady,
  onOpenCommandPalette,
}: TerminalViewProps) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const termRef = useRef<Terminal | null>(null);
  const fitRef = useRef<FitAddon | null>(null);
  const searchRef = useRef<SearchAddon | null>(null);
  const sessionIdRef = useRef<string | null>(null);

  const onReadyRef = useRef(onSessionReady);
  onReadyRef.current = onSessionReady;
  const onPaletteRef = useRef(onOpenCommandPalette);
  onPaletteRef.current = onOpenCommandPalette;
  const tabIdRef = useRef(tabId);
  tabIdRef.current = tabId;

  const [searchOpen, setSearchOpen] = useState(false);
  const [searchQuery, setSearchQuery] = useState('');

  // 初始化 xterm 实例
  useEffect(() => {
    const el = containerRef.current;
    if (!el) return;

    const term = new Terminal({
      fontFamily,
      fontSize,
      scrollback,
      cursorBlink: true,
      theme: {
        background: '#14171f',
        foreground: '#e5e7eb',
        cursor: '#60a5fa',
      },
    });
    const fit = new FitAddon();
    const search = new SearchAddon();
    term.loadAddon(fit);
    term.loadAddon(search);
    term.open(el);

    try {
      const webgl = new WebglAddon();
      webgl.onContextLoss(() => webgl.dispose());
      term.loadAddon(webgl);
    } catch {
      // WebGL 不可用时自动回退到默认渲染器
    }

    fit.fit();
    termRef.current = term;
    fitRef.current = fit;
    searchRef.current = search;

    // 选中即复制（通过 Tauri clipboard-manager 插件）
    const selSub = term.onSelectionChange(() => {
      const sel = term.getSelection();
      if (sel) {
        writeText(sel).catch(() => {});
      }
    });

    // 用户输入走二进制原始请求体
    const dataSub = term.onData((data) => {
      const sid = sessionIdRef.current;
      if (sid) {
        tshellApi.shellWrite(sid, encoder.encode(data)).catch(() => {});
      }
    });

    // Ctrl+Shift+F 搜索 / Ctrl+Shift+P 快捷命令速搜
    term.attachCustomKeyEventHandler((ev) => {
      if (ev.ctrlKey && ev.shiftKey && ev.type === 'keydown') {
        const k = ev.key.toLowerCase();
        if (k === 'f') {
          setSearchOpen((prev) => !prev);
          return false;
        }
        if (k === 'p') {
          onPaletteRef.current?.();
          return false;
        }
      }
      return true;
    });

    const ro = new ResizeObserver(() => {
      fit.fit();
      const sid = sessionIdRef.current;
      if (sid && term.cols > 0 && term.rows > 0) {
        tshellApi.shellResize(sid, term.cols, term.rows).catch(() => {});
      }
    });
    ro.observe(el);

    return () => {
      ro.disconnect();
      selSub.dispose();
      dataSub.dispose();
      const sid = sessionIdRef.current;
      sessionIdRef.current = null;
      if (sid) {
        tshellApi.shellClose(sid).catch(() => {});
      }
      term.dispose();
    };
  }, [fontFamily, fontSize, scrollback]);

  // 切回激活标签页时重新 fit 并聚焦
  useEffect(() => {
    if (active && fitRef.current && termRef.current) {
      fitRef.current.fit();
      termRef.current.focus();
      const sid = sessionIdRef.current;
      if (sid) {
        tshellApi
          .shellResize(sid, termRef.current.cols, termRef.current.rows)
          .catch(() => {});
      }
    }
  }, [active]);

  // 连接就绪或自动重连成功后打开（或恢复）shell session；
  // 严格保证：一次 effect 运行 = 一个 session，effect cleanup 必须关闭本次打开的 session
  useEffect(() => {
    if (!connected || !termRef.current) return;
    let cancelled = false;
    let openedSid: string | null = null;

    const term = termRef.current;
    if (reconnectSeq > 0) {
      term.write('\r\n\x1b[33m[连接已恢复，正在重新打开终端会话...]\x1b[0m\r\n');
    }

    const cols = Math.max(term.cols || 100, 40);
    const rows = Math.max(term.rows || 30, 12);
    const prevSid = sessionIdRef.current ?? undefined;

    tshellApi
      .shellOpen(
        connId,
        cols,
        rows,
        (chunk) => {
          if (!cancelled) {
            term.write(new Uint8Array(chunk));
          }
        },
        prevSid,
      )
      .then(({ sessionId }) => {
        if (cancelled) {
          tshellApi.shellClose(sessionId).catch(() => {});
          return;
        }
        openedSid = sessionId;
        sessionIdRef.current = sessionId;
        onReadyRef.current?.(tabIdRef.current, sessionId);
      })
      .catch((err) => {
        if (!cancelled) {
          term.write(`\r\n\x1b[31m[打开终端失败] ${String(err)}\x1b[0m\r\n`);
        }
      });

    return () => {
      cancelled = true;
      if (openedSid) {
        const sidToClose = openedSid;
        openedSid = null;
        if (sessionIdRef.current === sidToClose) {
          sessionIdRef.current = null;
        }
        tshellApi.shellClose(sidToClose).catch(() => {});
      }
    };
  }, [connId, connected, reconnectSeq]);

  // 右键粘贴（通过 Tauri clipboard-manager 插件）
  const handleContextMenu = async (e: React.MouseEvent) => {
    e.preventDefault();
    const sid = sessionIdRef.current;
    if (!sid) return;
    try {
      const text = await readText();
      if (text) {
        await tshellApi.shellWrite(sid, encoder.encode(text));
      }
    } catch {
      // 忽略剪贴板读取异常
    }
  };

  return (
    <div className={`terminal-pane ${active ? '' : 'hidden'}`} onContextMenu={handleContextMenu}>
      {bannerText && <div className="term-banner">{bannerText}</div>}
      {searchOpen && (
        <div className="term-search-bar">
          <input
            className="input-compact"
            autoFocus
            placeholder="搜索终端内容..."
            value={searchQuery}
            onChange={(e) => {
              setSearchQuery(e.target.value);
              searchRef.current?.findNext(e.target.value);
            }}
            onKeyDown={(e) => {
              if (e.key === 'Enter') searchRef.current?.findNext(searchQuery);
              if (e.key === 'Escape') setSearchOpen(false);
            }}
          />
          <button className="btn" onClick={() => searchRef.current?.findPrevious(searchQuery)}>
            上一个
          </button>
          <button className="btn" onClick={() => searchRef.current?.findNext(searchQuery)}>
            下一个
          </button>
          <button className="btn" onClick={() => setSearchOpen(false)}>
            ×
          </button>
        </div>
      )}
      <div className="xterm-wrapper" ref={containerRef} />
    </div>
  );
}
