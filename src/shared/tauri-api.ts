import { Channel, invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';

// ============================================================
// 核心领域类型
// ============================================================

export type ConnectKind = 'teleport' | 'direct';

export interface TeleportConnectParams {
  kind: 'teleport';
  tshPath?: string;
  cluster: string;
  proxy: string;
  teleportUser: string; // ~/.tsh/keys/<proxy>/<teleportUser>
  login: string;        // e.g. "root" | "ubuntu"
  hostname: string;
  /** 可选额外 principal（如用节点 UUID 或 IP 连接时补充） */
  extraPrincipals?: string[];
}

export interface DirectConnectParams {
  kind: 'direct';
  host: string;
  port: number;
  username: string;
  authType: 'password' | 'privateKey';
  /** keyring lookup key or inline secret for initial connect */
  credentialId?: string;
  password?: string;
  privateKeyPem?: string;
  passphrase?: string;
  /** TOFU: 用户确认首次指纹后传入 */
  acceptFingerprint?: string;
}

export type ConnectRequest = {
  connId: string;
} & (TeleportConnectParams | DirectConnectParams);

export interface ConnectResponse {
  connId: string;
  state: 'connected';
  hostFingerprint?: string;
}

export interface ExecResult {
  stdout: string;
  stderr: string;
  exitCode: number;
  elapsedMs: number;
}

export interface PingResult {
  elapsedMs: number;
}

export interface MonitorStatic {
  osName: string;
  kernelName: string;
  kernel: string;
  arch: string;
  hostname: string;
  cpuCores: number;
  cpuModel: string;
  cpuMhz: string;
  cpuCache: string;
  cpuBogomips: string;
  memTotalKb: number;
}

export interface CpuBreakdown {
  user: number;
  system: number;
  nice: number;
  idle: number;
  iowait: number;
  irq: number;
  softirq: number;
  steal: number;
}

export interface ProcessStat {
  rssKb: number;
  cpuPct: number;
  command: string;
}

export interface NetIfaceRate {
  iface: string;
  rxBps: number;
  txBps: number;
  rxBytes: number;
  txBytes: number;
}

export interface DiskMountStat {
  filesystem: string;
  mount: string;
  totalBytes: number;
  usedBytes: number;
  availBytes: number;
  usedPct: number;
}

export interface MonitorSample {
  timestampMs: number;
  loadAvg: [number, number, number];
  cpuPct: number | null;
  cpuBreakdown: CpuBreakdown | null;
  memTotalKb: number;
  memUsedKb: number;
  swapTotalKb: number;
  swapUsedKb: number;
  uptimeSecs: number;
  topByMem: ProcessStat[];
  topByCpu: ProcessStat[];
  defaultIface: string;
  routeSrcIp: string;
  interfaces: NetIfaceRate[];
  disks: DiskMountStat[];
}

export interface FileEntry {
  name: string;
  path: string;
  kind: 'dir' | 'file' | 'symlink' | 'other';
  linkIsDir: boolean;
  size: number;
  mtimeMs: number;
  permissions: string;
  modeOctal: string;
  owner: string;
  group: string;
}

export interface SftpListResult {
  entries: FileEntry[];
  mode: 'sftp' | 'fallback';
}

export interface SftpReadResult {
  data: number[]; // raw bytes (or Uint8Array)
  eof: boolean;
}

// ============================================================
// Events（连接状态、传输进度）
// ============================================================

export interface ConnStateEvent {
  connId: string;
  state: 'connecting' | 'connected' | 'reconnecting' | 'disconnected';
  error?: string;
  /** 单独识别权限拒绝，提示用户切换 login 而不是普通重连 */
  errorKind?: 'access_denied' | 'cert_expired' | 'host_key_rejected' | 'tsh_abnormal' | 'network';
}

export interface TransferProgressEvent {
  taskId: string;
  connId: string;
  direction: 'upload' | 'download';
  localPath: string;
  remotePath: string;
  totalBytes: number;
  transferredBytes: number;
  speedBytesPerSec: number;
  etaSeconds: number | null;
  status: 'queued' | 'running' | 'completed' | 'failed' | 'cancelled';
  error?: string;
}

export interface TshStatusActive {
  username: string;
  cluster: string;
  logins: string[];
  valid_until: string;
  profile_url: string;
}

export interface TeleportStatusResponse {
  loggedIn: boolean;
  active?: TshStatusActive | null;
  proxyHost?: string | null;
  error?: string | null;
}

export interface NodeGroup {
  id: string;
  name: string;
  sortOrder: number;
}

export interface HostNodeDto {
  id: string;
  source: 'teleport' | 'direct';
  uuid: string;
  hostname: string;
  addr: string;
  publicIp: string;
  sshPort: number;
  allIps: string[];
  labels: Record<string, string>;
  groupId: string | null;
  starred: boolean;
  lastLogin: string | null;
  isNew: boolean;
}

export interface NodesListResponse {
  nodes: HostNodeDto[];
  groups: NodeGroup[];
  newCount: number;
}

export interface AppSettings {
  tshPath: string;
  teleportProxy: string;
  teleportConnector: string;
  teleportCluster: string;
  defaultLogin: string;
  fontFamily: string;
  fontSize: number;
  scrollbackLines: number;
  saveSessionLogs: boolean;
}

export interface CmdCategory {
  id: string;
  name: string;
  sortOrder: number;
}

export interface CmdItem {
  id: string;
  categoryId: string;
  name: string;
  content: string;
  autoEnter: boolean;
  confirm: boolean;
  sortOrder: number;
  createdAt: number;
  updatedAt: number;
}

export interface CmdsBundle {
  categories: CmdCategory[];
  items: CmdItem[];
}

// ============================================================
// Tauri Commands（强类型 invoke 封装）
// ============================================================

export const tshellApi = {
  // 连接管理
  connect: (req: ConnectRequest) => invoke<ConnectResponse>('connect', { req }),
  disconnect: (connId: string) => invoke<void>('disconnect', { connId }),

  // 终端会话：
  // - 终端输出通过 tauri::ipc::Channel<InvokeResponseBody> (Raw(Vec<u8>)) 直接推送 ArrayBuffer，零 JSON 数组序列化
  // - 终端输入通过 Tauri 2 原始二进制请求体 (Uint8Array / ArrayBuffer) + Header 传 sessionId
  shellOpen: (
    connId: string,
    cols: number,
    rows: number,
    onData: (chunk: ArrayBuffer) => void,
    replaceSessionId?: string,
  ) => {
    const onOutput = new Channel<ArrayBuffer>();
    onOutput.onmessage = onData;
    return invoke<{ sessionId: string }>('shell_open', {
      connId,
      cols,
      rows,
      replaceSessionId: replaceSessionId ?? null,
      onOutput,
    });
  },
  shellWrite: (sessionId: string, data: Uint8Array | ArrayBuffer) =>
    invoke<void>('shell_write', data, {
      headers: { 'x-session-id': sessionId },
    }),
  shellResize: (sessionId: string, cols: number, rows: number) =>
    invoke<void>('shell_resize', { sessionId, cols, rows }),
  shellClose: (sessionId: string) => invoke<void>('shell_close', { sessionId }),

  // 独立 exec 通道（监控采集 & 延迟 ping）
  exec: (connId: string, cmd: string, timeoutMs = 5000) =>
    invoke<ExecResult>('exec', { connId, cmd, timeoutMs }),
  ping: (connId: string) => invoke<PingResult>('ping', { connId }),
  monitorStatic: (connId: string) => invoke<MonitorStatic>('monitor_static', { connId }),
  monitorSample: (connId: string) => invoke<MonitorSample>('monitor_sample', { connId }),

  // SFTP 文件管理（单连接复用唯一 SftpSession；大文件在 Rust 侧直接流式读写磁盘）
  defaultDownloadDir: () => invoke<string>('default_download_dir'),
  sftpList: (connId: string, path: string) =>
    invoke<SftpListResult>('sftp_list', { connId, path }),
  sftpStat: (connId: string, path: string) =>
    invoke<FileEntry>('sftp_stat', { connId, path }),
  sftpMkdir: (connId: string, path: string) =>
    invoke<void>('sftp_mkdir', { connId, path }),
  sftpRename: (connId: string, oldPath: string, newPath: string) =>
    invoke<void>('sftp_rename', { connId, oldPath, newPath }),
  sftpRemove: (connId: string, path: string, recursive = false) =>
    invoke<void>('sftp_remove', { connId, path, recursive }),
  sftpChmod: (connId: string, path: string, modeOctal: string) =>
    invoke<void>('sftp_chmod', { connId, path, modeOctal }),
  sftpRead: (connId: string, path: string, offset: number, len: number) =>
    invoke<SftpReadResult>('sftp_read', { connId, path, offset, len }),
  sftpWrite: (connId: string, path: string, offset: number, data: number[], truncate = false) =>
    invoke<{ written: number }>('sftp_write', { connId, path, offset, data, truncate }),
  sftpDownload: (connId: string, taskId: string, remotePath: string, localPath: string) =>
    invoke<void>('sftp_download', { connId, taskId, remotePath, localPath }),
  sftpUpload: (connId: string, taskId: string, localPath: string, remotePath: string) =>
    invoke<void>('sftp_upload', { connId, taskId, localPath, remotePath }),
  transferCancel: (taskId: string) => invoke<void>('transfer_cancel', { taskId }),

  // M1 Teleport 状态、节点列表（30s 缓存）、分组与设置
  teleportStatus: () => invoke<TeleportStatusResponse>('teleport_status'),
  teleportLogin: () => invoke<void>('teleport_login'),
  nodesList: (forceRefresh = false) =>
    invoke<NodesListResponse>('nodes_list', { forceRefresh }),
  nodesToggleStar: (nodeId: string, starred: boolean) =>
    invoke<void>('nodes_toggle_star', { nodeId, starred }),
  nodesSetGroup: (nodeId: string, groupId: string | null) =>
    invoke<void>('nodes_set_group', { nodeId, groupId }),
  nodesSetLastLogin: (nodeId: string, login: string) =>
    invoke<void>('nodes_set_last_login', { nodeId, login }),
  groupsCreate: (name: string) => invoke<NodeGroup>('groups_create', { name }),
  groupsDelete: (groupId: string) => invoke<void>('groups_delete', { groupId }),
  settingsGet: () => invoke<AppSettings>('settings_get'),
  settingsSave: (settings: AppSettings) => invoke<AppSettings>('settings_save', { settings }),

  // M3 快捷命令
  cmdsList: () => invoke<CmdsBundle>('cmds_list'),
  cmdCategoryUpsert: (name: string, id?: string) =>
    invoke<CmdCategory>('cmd_category_upsert', { id: id ?? null, name }),
  cmdCategoryDelete: (id: string) => invoke<void>('cmd_category_delete', { id }),
  cmdCategoryReorder: (orderedIds: string[]) =>
    invoke<void>('cmd_category_reorder', { orderedIds }),
  cmdItemUpsert: (payload: {
    id?: string;
    categoryId: string;
    name: string;
    content: string;
    autoEnter: boolean;
    confirm: boolean;
  }) =>
    invoke<CmdItem>('cmd_item_upsert', {
      id: payload.id ?? null,
      categoryId: payload.categoryId,
      name: payload.name,
      content: payload.content,
      autoEnter: payload.autoEnter,
      confirm: payload.confirm,
    }),
  cmdItemDelete: (id: string) => invoke<void>('cmd_item_delete', { id }),
  cmdItemReorder: (categoryId: string, orderedIds: string[]) =>
    invoke<void>('cmd_item_reorder', { categoryId, orderedIds }),
  cmdsExport: () => invoke<string>('cmds_export'),
  cmdsImport: (json: string, mode: 'merge' | 'replace') =>
    invoke<CmdsBundle>('cmds_import', { json, mode }),

  // 事件订阅
  onConnState: (cb: (ev: ConnStateEvent) => void): Promise<UnlistenFn> =>
    listen<ConnStateEvent>('tshell://conn-state', (e) => cb(e.payload)),
  onTransferProgress: (cb: (ev: TransferProgressEvent) => void): Promise<UnlistenFn> =>
    listen<TransferProgressEvent>('tshell://transfer-progress', (e) => cb(e.payload)),
};
