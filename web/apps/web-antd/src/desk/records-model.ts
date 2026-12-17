import { canManage, type Role } from './users-access.ts';

export interface Session {
  id: string;
  userId: string;
  username: string;
  deviceId: string;
  deviceName: string;
  permission: 'view' | 'control';
  controllerIp: string;
  relayAddr: string;
  reconnectOf?: string;
  // 票据带安全桌面许可：这次远控可以进入 Windows 登录界面、锁屏和 UAC 提示。
  secureDesktop?: boolean;
  state: string;
  path: string;
  reason: string;
  issuedAtMs: number;
  reservedAtMs?: number;
  startedAtMs?: number;
  endedAtMs?: number;
  revokedAtMs?: number;
  endEstimated: boolean;
}

// 远控期间被控端报告的事实：进入或离开安全桌面、控制台上的新登录。
export interface SessionFact {
  seq: number;
  type: string;
  atMs: number;
  detail: string;
}

export interface AuditLog {
  id: string;
  actorId: string;
  ip: string;
  action: string;
  object: string;
  before: string;
  after: string;
  atMs: number;
}

const actions: Record<string, string> = {
  'user.create': '新建用户',
  'user.update': '更新用户',
  'user.delete': '删除用户',
  'user.reset_password': '重置密码',
  'user.reset_totp': '重置 TOTP',
  'user_group.create': '新建用户组',
  'user_group.update': '编辑用户组',
  'user_group.delete': '删除用户组',
  'user_group.add': '添加用户组成员',
  'user_group.remove': '移出用户组成员',
  'device.approve': '批准设备入网',
  'device.rename': '重命名设备',
  'device.enable': '启用设备',
  'device.disable': '禁用设备',
  'device.delete': '删除设备',
  'device.secure_desktop': '修改安全桌面访问',
  'device.log.read': '调阅设备日志',
  'device_group.create': '新建设备组',
  'device_group.update': '编辑设备组',
  'device_group.delete': '删除设备组',
  'device_group.add': '添加设备组成员',
  'device_group.remove': '移出设备组成员',
  'enrollment_token.create': '创建入网令牌',
  'enrollment_token.revoke': '撤销入网令牌',
  'policy.create': '新建授权策略',
  'policy.update': '修改授权策略',
  'policy.delete': '删除授权策略',
  'session.terminate': '强制断开会话',
  'settings.update': '更新系统设置',
};

export const actionOptions = Object.entries(actions).map(([value, label]) => ({ value, label }));

const states: Record<string, string> = {
  issued: '已签发',
  reserved: '已预留',
  established: '已建立',
  ended: '已结束',
  failed: '失败',
};

const reasons: Record<string, string> = {
  NOT_AUTHORIZED: '没有访问权限',
  DEVICE_OFFLINE: '设备离线',
  DEVICE_BUSY: '设备已被占用',
  NO_ACTIVE_SESSION: '没有可用的图形会话',
  DESKTOP_UNAVAILABLE: '桌面不可用',
  UNSUPPORTED_ENVIRONMENT: '不支持当前桌面环境',
  RECONNECT_REFUSED: '重连被拒绝',
  PERMISSION_NOT_GRANTED: '未授予系统权限',
  TICKET_INVALID: '票据无效或已过期',
  CONNECT_FAILED: '连接失败',
  VERSION_MISMATCH: '协议版本不兼容',
  REVOKED: '授权已撤销',
  AUTH_CONFIRM_TIMEOUT: '授权确认超时',
  LOCAL_SESSION_CHANGED: '本地图形会话已变化',
  CHANNEL_LOST: '通道中断',
  BYE: '主控端结束会话',
  NOT_CONNECTED: '未发起连接',
  ESTABLISH_TIMEOUT: '建立超时',
  LOST_CONTACT: '失去联系',
};

export function actionLabel(action: string): string {
  return actions[action] ?? action;
}

export function stateLabel(state: string): string {
  return states[state] ?? state;
}

export function reasonLabel(reason: string): string {
  return reasons[reason] ?? reason;
}

const facts: Record<string, string> = {
  SECURE_DESKTOP_ENTERED: '进入安全桌面',
  SECURE_DESKTOP_LEFT: '离开安全桌面',
  LOGON: '远控期间登录',
};

export function factLabel(type: string): string {
  return facts[type] ?? type;
}

export function canTerminate(role: Role | undefined, state: string) {
  return canManage(role) && ['issued', 'reserved', 'established'].includes(state);
}

export function snapshot(raw: string) {
  try {
    const value = JSON.parse(raw);
    return value === null ? '—' : JSON.stringify(value, null, 2);
  } catch {
    return raw || '—';
  }
}

export function identityOptions(rows: { id: string; name: string }[]) {
  return rows.map(({ id, name }) => ({ id, name, value: `${name} · ${id}` }));
}

// 名称只辅助查找。允许直接输入已删除用户或设备的 ID。
export function identityId(text: string | undefined, options: ReturnType<typeof identityOptions>) {
  const input = text?.trim().toLowerCase();
  if (!input) return;
  if (/^[0-9a-f]{32}$/.test(input)) return input;
  const selected = options.find((item) => item.value.toLowerCase() === input);
  if (selected) return selected.id;
  const matches = options.filter((item) => item.name.toLowerCase() === input);
  if (matches.length > 1) throw new Error('有多个同名对象，请从列表中选择或输入完整 ID');
  if (!matches[0]) throw new Error('请从列表中选择或输入完整的 32 位 ID');
  return matches[0].id;
}

export type RecordKind = 'sessions' | 'audit';
export interface RecordFilters {
  personId?: string;
  deviceId?: string;
  action?: string;
  fromMs?: number;
  toMs?: number;
}

export function recordsPath(kind: RecordKind, filters: RecordFilters, page: number, size: number) {
  const params = new URLSearchParams({ page: String(page), pageSize: String(size) });
  const { personId, deviceId, action, fromMs, toMs } = filters;
  if (personId) params.set(kind === 'sessions' ? 'userId' : 'actorId', personId);
  if (kind === 'sessions' && deviceId) params.set('deviceId', deviceId);
  if (kind === 'audit' && action) params.set('action', action);
  if (fromMs != null && toMs != null && fromMs > toMs) throw new Error('起始时间不能晚于结束时间');
  if (fromMs != null) params.set('fromMs', String(fromMs));
  if (toMs != null) params.set('toMs', String(toMs));
  return `/admin/${kind === 'sessions' ? 'sessions' : 'audit-logs'}?${params}`;
}
