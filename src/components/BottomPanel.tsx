import { useEffect, useMemo, useState } from 'react';
import { writeText } from '@tauri-apps/plugin-clipboard-manager';
import {
  tshellApi,
  type CmdCategory,
  type CmdItem,
  type CmdsBundle,
} from '../shared/tauri-api';
import { FileManager } from './FileManager';

export type SendTargetMode = 'current' | 'all' | 'selected';

export interface ConnectedTabSummary {
  tabId: string;
  label: string;
  connected: boolean;
}

interface BottomPanelProps {
  bundle: CmdsBundle;
  onBundleChange: (next: CmdsBundle) => void;
  connectedTabs: ConnectedTabSummary[];
  activeConnId: string | null;
  activeConnected: boolean;
  activeSessionId: string | null;
  onSendCommand: (
    item: { name: string; content: string; autoEnter: boolean; confirm: boolean },
    mode: SendTargetMode,
    selectedTabIds: string[],
  ) => void;
  onPrompt: (title: string, placeholder: string, initial: string, cb: (val: string) => void) => void;
  onConfirm: (title: string, message: string, cb: () => void) => void;
  onAlert: (title: string, message: string) => void;
}

export function BottomPanel({
  bundle,
  onBundleChange,
  connectedTabs,
  activeConnId,
  activeConnected,
  activeSessionId,
  onSendCommand,
  onPrompt,
  onConfirm,
  onAlert,
}: BottomPanelProps) {
  const [collapsed, setCollapsed] = useState(false);
  const [height, setHeight] = useState(220);
  const [activeTab, setActiveTab] = useState<'commands' | 'files'>('commands');

  const [selectedCatId, setSelectedCatId] = useState<string>('');
  const [editingId, setEditingId] = useState<string | null>(null);
  const [edName, setEdName] = useState('');
  const [edCatId, setEdCatId] = useState('');
  const [edContent, setEdContent] = useState('');
  const [edAutoEnter, setEdAutoEnter] = useState(true);
  const [edConfirm, setEdConfirm] = useState(false);

  const [sendMode, setSendMode] = useState<SendTargetMode>('current');
  const [checkedTabIds, setCheckedTabIds] = useState<string[]>([]);
  const [pickerOpen, setPickerOpen] = useState(false);

  const [dragCatId, setDragCatId] = useState<string | null>(null);
  const [dragItemId, setDragItemId] = useState<string | null>(null);

  const [ctxCat, setCtxCat] = useState<{ cat: CmdCategory; x: number; y: number } | null>(null);
  const [ioModal, setIoModal] = useState<
    | { kind: 'export'; text: string }
    | { kind: 'import'; text: string; mode: 'merge' | 'replace' }
    | null
  >(null);

  useEffect(() => {
    if (!selectedCatId && bundle.categories.length > 0) {
      setSelectedCatId(bundle.categories[0].id);
      setEdCatId(bundle.categories[0].id);
    } else if (
      selectedCatId &&
      bundle.categories.length > 0 &&
      !bundle.categories.some((c) => c.id === selectedCatId)
    ) {
      setSelectedCatId(bundle.categories[0].id);
    }
  }, [bundle.categories, selectedCatId]);

  // 点击空白处关闭分类右键菜单
  useEffect(() => {
    if (!ctxCat) return;
    const close = () => setCtxCat(null);
    window.addEventListener('click', close);
    return () => window.removeEventListener('click', close);
  }, [ctxCat]);

  const startResize = (e: React.MouseEvent) => {
    e.preventDefault();
    const startY = e.clientY;
    const startH = height;
    const onMove = (ev: MouseEvent) => {
      const next = Math.min(400, Math.max(160, startH + (startY - ev.clientY)));
      setHeight(next);
    };
    const onUp = () => {
      window.removeEventListener('mousemove', onMove);
      window.removeEventListener('mouseup', onUp);
    };
    window.addEventListener('mousemove', onMove);
    window.addEventListener('mouseup', onUp);
  };

  const currentItems = useMemo(
    () =>
      bundle.items
        .filter((i) => i.categoryId === selectedCatId)
        .sort((a, b) => a.sortOrder - b.sortOrder),
    [bundle.items, selectedCatId],
  );

  const loadIntoEditor = (item: CmdItem) => {
    setEditingId(item.id);
    setEdName(item.name);
    setEdCatId(item.categoryId);
    setEdContent(item.content);
    setEdAutoEnter(item.autoEnter);
    setEdConfirm(item.confirm);
  };

  const resetEditor = () => {
    setEditingId(null);
    setEdName('');
    setEdCatId(selectedCatId || bundle.categories[0]?.id || '');
    setEdContent('');
    setEdAutoEnter(true);
    setEdConfirm(false);
  };

  const reloadBundle = async () => {
    const next = await tshellApi.cmdsList();
    onBundleChange(next);
  };

  const handleSave = async (asNew = false) => {
    if (!edName.trim()) {
      onAlert('提示', '请填写命令名称。');
      return;
    }
    const targetCat = edCatId || selectedCatId || bundle.categories[0]?.id;
    if (!targetCat) {
      onAlert('提示', '请先创建一个命令分类。');
      return;
    }
    const saved = await tshellApi.cmdItemUpsert({
      id: asNew ? undefined : editingId ?? undefined,
      categoryId: targetCat,
      name: edName.trim(),
      content: edContent,
      autoEnter: edAutoEnter,
      confirm: edConfirm,
    });
    setEditingId(saved.id);
    await reloadBundle();
  };

  const handleDeleteItem = () => {
    if (!editingId) return;
    onConfirm('删除命令', `确认删除快捷命令「${edName}」？`, async () => {
      await tshellApi.cmdItemDelete(editingId);
      resetEditor();
      await reloadBundle();
    });
  };

  const handleNewCategory = () => {
    onPrompt('新建命令分类', '输入分类名称...', '', async (name) => {
      if (!name.trim()) return;
      const cat = await tshellApi.cmdCategoryUpsert(name.trim());
      setSelectedCatId(cat.id);
      await reloadBundle();
    });
  };

  const handleDropCategory = async (targetId: string) => {
    if (!dragCatId || dragCatId === targetId) return;
    const ids = bundle.categories.map((c) => c.id);
    const from = ids.indexOf(dragCatId);
    const to = ids.indexOf(targetId);
    if (from < 0 || to < 0) return;
    ids.splice(from, 1);
    ids.splice(to, 0, dragCatId);
    setDragCatId(null);
    await tshellApi.cmdCategoryReorder(ids);
    await reloadBundle();
  };

  const handleDropItem = async (targetId: string) => {
    if (!dragItemId || dragItemId === targetId || !selectedCatId) return;
    const ids = currentItems.map((i) => i.id);
    const from = ids.indexOf(dragItemId);
    const to = ids.indexOf(targetId);
    if (from < 0 || to < 0) return;
    ids.splice(from, 1);
    ids.splice(to, 0, dragItemId);
    setDragItemId(null);
    await tshellApi.cmdItemReorder(selectedCatId, ids);
    await reloadBundle();
  };

  const handleExport = async () => {
    const json = await tshellApi.cmdsExport();
    setIoModal({ kind: 'export', text: json });
  };

  const handleImportSubmit = async () => {
    if (!ioModal || ioModal.kind !== 'import') return;
    try {
      const next = await tshellApi.cmdsImport(ioModal.text, ioModal.mode);
      onBundleChange(next);
      setIoModal(null);
    } catch (err) {
      onAlert('导入失败', String(err));
    }
  };

  const toggleCheckedTab = (tabId: string) => {
    setCheckedTabIds((prev) =>
      prev.includes(tabId) ? prev.filter((id) => id !== tabId) : [...prev, tabId],
    );
  };

  return (
    <section
      className={`bottom-panel ${collapsed ? 'collapsed' : ''}`}
      style={collapsed ? undefined : { height }}
    >
      {!collapsed && <div className="bottom-resizer" onMouseDown={startResize} />}

      <div className="bottom-header">
        <div className="bottom-tabs">
          <button
            className={`bottom-tab ${activeTab === 'commands' ? 'active' : ''}`}
            onClick={() => {
              setActiveTab('commands');
              if (collapsed) setCollapsed(false);
            }}
          >
            命令
          </button>
          <button
            className={`bottom-tab ${activeTab === 'files' ? 'active' : ''}`}
            onClick={() => {
              setActiveTab('files');
              if (collapsed) setCollapsed(false);
            }}
          >
            文件
          </button>
        </div>

        <button className="mini-btn" onClick={() => setCollapsed((v) => !v)}>
          {collapsed ? '展开 ▴' : '收起 ▾'}
        </button>
      </div>

      {!collapsed && activeTab === 'files' && (
        <FileManager
          connId={activeConnId}
          connected={activeConnected}
          activeSessionId={activeSessionId}
          visible={!collapsed && activeTab === 'files'}
          onPrompt={onPrompt}
          onConfirm={onConfirm}
          onAlert={onAlert}
        />
      )}

      {!collapsed && activeTab === 'commands' && (
        <div className="cmd-workspace">
          <div className="cmd-columns">
            {/* 左：分类列表 */}
            <div className="cmd-cats">
              <div className="cmd-col-head">
                <span>分类</span>
                <button className="mini-btn" onClick={handleNewCategory}>
                  +
                </button>
              </div>
              <div className="cmd-cat-list">
                {bundle.categories.map((cat) => (
                  <div
                    key={cat.id}
                    draggable
                    onDragStart={() => setDragCatId(cat.id)}
                    onDragOver={(e) => e.preventDefault()}
                    onDrop={() => handleDropCategory(cat.id)}
                    onClick={() => setSelectedCatId(cat.id)}
                    onContextMenu={(e) => {
                      e.preventDefault();
                      setCtxCat({ cat, x: e.clientX, y: e.clientY });
                    }}
                    className={`cmd-cat-row ${cat.id === selectedCatId ? 'active' : ''}`}
                    title="右键重命名/删除，拖拽排序"
                  >
                    <span>{cat.name}</span>
                  </div>
                ))}
              </div>
            </div>

            {/* 中：命令按钮网格 */}
            <div className="cmd-grid-col">
              <div className="cmd-grid">
                {currentItems.map((item) => (
                  <div
                    key={item.id}
                    draggable
                    onDragStart={() => setDragItemId(item.id)}
                    onDragOver={(e) => e.preventDefault()}
                    onDrop={() => handleDropItem(item.id)}
                    className={`cmd-btn-card ${editingId === item.id ? 'editing' : ''} ${
                      !item.content.trim() ? 'empty-cmd' : ''
                    }`}
                    title={item.content || '内容为空，点右侧齿轮编辑'}
                  >
                    <button
                      className="cmd-btn-run"
                      onClick={() => {
                        if (!item.content.trim()) {
                          loadIntoEditor(item);
                          return;
                        }
                        onSendCommand(item, sendMode, checkedTabIds);
                      }}
                    >
                      {item.name}
                    </button>
                    <button
                      className="cmd-btn-gear"
                      title="编辑命令"
                      onClick={() => loadIntoEditor(item)}
                    >
                      ⚙
                    </button>
                  </div>
                ))}
              </div>
            </div>

            {/* 右：命令编辑器 */}
            <div className="cmd-editor">
              <div className="cmd-ed-row">
                <input
                  className="input-compact"
                  style={{ flex: 1 }}
                  placeholder="命令名称"
                  value={edName}
                  onChange={(e) => setEdName(e.target.value)}
                />
                <select
                  className="select-compact"
                  value={edCatId}
                  onChange={(e) => setEdCatId(e.target.value)}
                >
                  {bundle.categories.map((c) => (
                    <option key={c.id} value={c.id}>
                      {c.name}
                    </option>
                  ))}
                </select>
              </div>
              <textarea
                className="cmd-textarea"
                placeholder="命令内容（支持 {ip} {hostname} {user} {uuid}）"
                value={edContent}
                onChange={(e) => setEdContent(e.target.value)}
              />
              <div className="cmd-ed-footer">
                <label className="cmd-chk">
                  <input
                    type="checkbox"
                    checked={edAutoEnter}
                    onChange={(e) => setEdAutoEnter(e.target.checked)}
                  />
                  自动回车
                </label>
                <label className="cmd-chk">
                  <input
                    type="checkbox"
                    checked={edConfirm}
                    onChange={(e) => setEdConfirm(e.target.checked)}
                  />
                  需要确认
                </label>
                <div className="cmd-ed-btns">
                  <button className="mini-btn" onClick={resetEditor}>
                    新建
                  </button>
                  <button className="mini-btn btn-primary" onClick={() => handleSave(false)}>
                    保存
                  </button>
                  {editingId && (
                    <>
                      <button className="mini-btn" onClick={() => handleSave(true)}>
                        另存为
                      </button>
                      <button className="mini-btn" onClick={handleDeleteItem}>
                        删除
                      </button>
                    </>
                  )}
                </div>
              </div>
            </div>
          </div>

          {/* 底部发送与导入导出栏 */}
          <div className="cmd-footer-bar">
            <div className="cmd-send-group">
              <span>发送到:</span>
              <select
                className="select-compact"
                value={sendMode}
                onChange={(e) => {
                  const v = e.target.value as SendTargetMode;
                  setSendMode(v);
                  if (v === 'selected') setPickerOpen(true);
                  else setPickerOpen(false);
                }}
              >
                <option value="current">当前会话</option>
                <option value="all">全部会话 ({connectedTabs.length})</option>
                <option value="selected">勾选会话 ({checkedTabIds.length})</option>
              </select>
              {sendMode === 'selected' && (
                <div className="picker-anchor">
                  <button className="mini-btn" onClick={() => setPickerOpen((v) => !v)}>
                    选择会话 ▾
                  </button>
                  {pickerOpen && (
                    <div className="session-picker">
                      {connectedTabs.length === 0 ? (
                        <div className="picker-empty">暂无已连接会话</div>
                      ) : (
                        connectedTabs.map((t) => (
                          <label key={t.tabId} className="picker-row">
                            <input
                              type="checkbox"
                              checked={checkedTabIds.includes(t.tabId)}
                              onChange={() => toggleCheckedTab(t.tabId)}
                            />
                            <span>{t.label}</span>
                          </label>
                        ))
                      )}
                    </div>
                  )}
                </div>
              )}
              <button
                className="btn btn-primary"
                onClick={() => {
                  if (!edContent.trim()) {
                    onAlert('提示', '右侧编辑器内容为空，请先输入或点击命令按钮。');
                    return;
                  }
                  onSendCommand(
                    {
                      name: edName.trim() || '自定义命令',
                      content: edContent,
                      autoEnter: edAutoEnter,
                      confirm: edConfirm,
                    },
                    sendMode,
                    checkedTabIds,
                  );
                }}
              >
                发送
              </button>
              <span className="m-muted">Ctrl+Shift+P 速搜命令</span>
            </div>

            <div className="cmd-send-group">
              <button
                className="btn"
                onClick={() => setIoModal({ kind: 'import', text: '', mode: 'merge' })}
              >
                导入
              </button>
              <button className="btn" onClick={handleExport}>
                导出
              </button>
            </div>
          </div>
        </div>
      )}

      {/* 分类右键菜单 */}
      {ctxCat && (
        <div
          className="cmd-ctx-menu"
          style={{ left: ctxCat.x, top: ctxCat.y }}
          onClick={(e) => e.stopPropagation()}
        >
          <button
            onClick={() => {
              const target = ctxCat.cat;
              setCtxCat(null);
              onPrompt('重命名分类', '输入新分类名...', target.name, async (name) => {
                if (!name.trim()) return;
                await tshellApi.cmdCategoryUpsert(name.trim(), target.id);
                await reloadBundle();
              });
            }}
          >
            重命名
          </button>
          <button
            onClick={() => {
              const target = ctxCat.cat;
              setCtxCat(null);
              onConfirm(
                '删除分类',
                `确认删除分类「${target.name}」及其下所有命令？`,
                async () => {
                  await tshellApi.cmdCategoryDelete(target.id);
                  await reloadBundle();
                },
              );
            }}
          >
            删除
          </button>
        </div>
      )}

      {/* 导入 / 导出弹窗 */}
      {ioModal && (
        <div className="modal-overlay" onClick={() => setIoModal(null)}>
          <div className="modal-box" style={{ width: 500 }} onClick={(e) => e.stopPropagation()}>
            <div className="modal-title">
              {ioModal.kind === 'export' ? '导出快捷命令 JSON' : '导入快捷命令 JSON'}
            </div>
            <div className="modal-content">
              {ioModal.kind === 'import' && (
                <div style={{ display: 'flex', gap: 12 }}>
                  <label className="cmd-chk">
                    <input
                      type="radio"
                      checked={ioModal.mode === 'merge'}
                      onChange={() => setIoModal({ ...ioModal, mode: 'merge' })}
                    />
                    合并导入 (merge)
                  </label>
                  <label className="cmd-chk">
                    <input
                      type="radio"
                      checked={ioModal.mode === 'replace'}
                      onChange={() => setIoModal({ ...ioModal, mode: 'replace' })}
                    />
                    覆盖替换 (replace)
                  </label>
                </div>
              )}
              <textarea
                className="cmd-textarea"
                style={{ height: 220 }}
                readOnly={ioModal.kind === 'export'}
                placeholder="粘贴 JSON 内容..."
                value={ioModal.text}
                onChange={(e) => {
                  if (ioModal.kind === 'import') {
                    setIoModal({ ...ioModal, text: e.target.value });
                  }
                }}
              />
            </div>
            <div className="modal-footer">
              <button className="btn" onClick={() => setIoModal(null)}>
                关闭
              </button>
              {ioModal.kind === 'export' ? (
                <button
                  className="btn btn-primary"
                  onClick={async () => {
                    await writeText(ioModal.text).catch(() => {});
                    setIoModal(null);
                  }}
                >
                  复制 JSON
                </button>
              ) : (
                <button className="btn btn-primary" onClick={handleImportSubmit}>
                  确认导入
                </button>
              )}
            </div>
          </div>
        </div>
      )}
    </section>
  );
}
