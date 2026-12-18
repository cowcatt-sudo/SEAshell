import { useEffect, useRef, useState } from 'react';
import { basicSetup, EditorView } from 'codemirror';
import { EditorState } from '@codemirror/state';

interface CodeEditorModalProps {
  remotePath: string;
  initialContent: string;
  onSave: (content: string) => Promise<void>;
  onClose: () => void;
}

export function CodeEditorModal({
  remotePath,
  initialContent,
  onSave,
  onClose,
}: CodeEditorModalProps) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const viewRef = useRef<EditorView | null>(null);
  const [saving, setSaving] = useState(false);
  const [dirty, setDirty] = useState(false);
  const [saveMsg, setSaveMsg] = useState('');

  useEffect(() => {
    const el = hostRef.current;
    if (!el) return;

    const state = EditorState.create({
      doc: initialContent,
      extensions: [
        basicSetup,
        EditorView.updateListener.of((u) => {
          if (u.docChanged) {
            setDirty(true);
            setSaveMsg('');
          }
        }),
        EditorView.theme({
          '&': { height: '100%', fontSize: '12px' },
          '.cm-scroller': {
            overflow: 'auto',
            fontFamily: 'JetBrains Mono, Consolas, monospace',
          },
        }),
      ],
    });

    const view = new EditorView({ state, parent: el });
    viewRef.current = view;

    return () => {
      view.destroy();
      viewRef.current = null;
    };
  }, [initialContent]);

  const handleSave = async () => {
    if (!viewRef.current || saving) return;
    setSaving(true);
    setSaveMsg('');
    try {
      const content = viewRef.current.state.doc.toString();
      await onSave(content);
      setDirty(false);
      setSaveMsg('已回传保存');
    } catch (err) {
      setSaveMsg(`保存失败: ${String(err)}`);
    } finally {
      setSaving(false);
    }
  };

  return (
    <div
      className="modal-overlay"
      onClick={onClose}
      onKeyDown={(e) => {
        if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's') {
          e.preventDefault();
          void handleSave();
        } else if (e.key === 'Escape') {
          onClose();
        }
      }}
    >
      <div className="editor-modal" onClick={(e) => e.stopPropagation()}>
        <div className="details-header">
          <span>
            编辑远端文件：{remotePath}
            {dirty ? ' *' : ''}
          </span>
          <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
            {saveMsg && <span className="m-muted">{saveMsg}</span>}
            <button className="mini-btn btn-primary" disabled={saving} onClick={handleSave}>
              {saving ? '保存中...' : '保存 (Ctrl+S)'}
            </button>
            <button className="mini-btn" onClick={onClose}>
              关闭 ×
            </button>
          </div>
        </div>
        <div className="editor-cm-host" ref={hostRef} />
      </div>
    </div>
  );
}
