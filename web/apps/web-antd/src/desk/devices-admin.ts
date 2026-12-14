// Go 的 len(string) 计算 UTF-8 字节数。
export function checkedName(input: string) {
  const name = input.trim();
  if (!name || name.includes('\0') || new TextEncoder().encode(name).length > 128) {
    throw new Error('名称需为 1 到 128 个字节，不能包含空字符');
  }
  return name;
}

export const stateAction = {
  pending: 'approve',
  active: 'disable',
  disabled: 'enable',
} as const;

type PermissionStatus = 'denied' | 'granted' | 'unknown';

export interface Device {
  id: string;
  name: string;
  hostname: string;
  os: string;
  osVersion: string;
  clientVersion: string;
  publicKey: string;
  state: keyof typeof stateAction;
  method: 'approval' | 'desktop' | 'token';
  enrolledAtMs: number;
  lastOnlineMs: number;
  online: boolean;
  remoteControlAllowed?: boolean | null;
  macosAccessibility: PermissionStatus;
  macosScreenRecording: PermissionStatus;
  secureDesktopAccess: boolean;
  // 在线的独立服务 Windows 设备上报本机管理员开关，旧版视为未开启；离线时不返回。
  supportsSecureDesktop?: boolean;
}

function isMacOS(os: string) {
  return ['darwin', 'macos'].includes(os.toLowerCase());
}

// Windows 只支持独立服务。macOS 两种入网方式都支持，桌面客户端以本机无人值守作为设备端开关。
export function secureDesktopCapable(device: Pick<Device, 'method' | 'os'>) {
  return (device.os === 'windows' && device.method !== 'desktop') || isMacOS(device.os);
}

export function secureDesktopImpact(device: Pick<Device, 'method' | 'os'>) {
  if (!isMacOS(device.os)) {
    return '开启后，拥有完全控制权限的用户可在 Windows 登录界面、锁屏和 UAC 提示上远程操作，无需本机确认。设备端还需本机管理员开启才会生效。';
  }
  const local =
    device.method === 'desktop'
      ? '设备端还需在桌面客户端开启无人值守才会生效。'
      : '设备端还需本机管理员执行 desk-agent config secure-desktop on 才会生效。';
  return `开启后，拥有完全控制权限的用户可在 Mac 锁屏界面输入密码解锁，无需本机确认，断开后重新锁屏。${local}`;
}

// 后台和设备端都开启才生效，见安全桌面设计第 4 节。
export function secureDesktopLabel(
  device: Pick<Device, 'secureDesktopAccess' | 'supportsSecureDesktop'>,
) {
  if (!device.secureDesktopAccess) return '已关闭';
  if (device.supportsSecureDesktop === true) return '已生效';
  if (device.supportsSecureDesktop === false) return '后台已开启，设备端未开启';
  // 旧版设备在线时上报 false，与未开启的新版相同，无法区分版本。
  return '后台已开启，设备离线';
}

export function remoteControlLabel(allowed: Device['remoteControlAllowed']) {
  if (allowed == null) return '未知';
  return allowed ? '已开启' : '已关闭';
}

export function filterDevices(rows: Device[], state: Device['state'] | 'all', keyword: string) {
  const search = keyword.trim().toLowerCase();
  return rows.filter(
    (d) =>
      (state === 'all' || state === d.state) &&
      [d.name, d.hostname, d.id].some((s) => s.toLowerCase().includes(search)),
  );
}

export function missingPermissions(device: Device) {
  const denied: string[] = [];
  if (device.macosScreenRecording === 'denied') denied.push('屏幕录制');
  if (device.macosAccessibility === 'denied') denied.push('辅助功能');
  return denied;
}

export interface EnrollmentToken {
  id: string;
  createdBy: string;
  groupId: string;
  maxUses: number;
  uses: number;
  expiresAtMs: number;
  revoked: boolean;
}

export function tokenState(token: EnrollmentToken, now: number) {
  if (token.revoked) return 'revoked';
  if (token.expiresAtMs <= now) return 'expired';
  if (token.uses >= token.maxUses) return 'exhausted';
  return 'available';
}

export function tokenPayload(
  draft: { maxUses: number | null; groupId?: string; expiresAtMs: number },
  now: number,
) {
  const { maxUses, expiresAtMs } = draft;
  if (!maxUses || maxUses < 1 || !Number.isSafeInteger(maxUses)) {
    throw new Error('可用次数须为正整数');
  }
  if (!Number.isSafeInteger(expiresAtMs) || expiresAtMs <= now) {
    throw new Error('请选择晚于当前时间的过期时间');
  }
  return { groupId: draft.groupId || '', maxUses, expiresAtMs };
}

export interface PolicyDraft {
  name: string;
  subjectType: 'user' | 'user_group';
  subjectId?: string;
  targetType: 'device' | 'device_group';
  targetId?: string;
  permission: 'control' | 'view';
}

// 写入接口拒绝多余字段，编辑时不能带入 id、createdBy。
export function policyPayload(draft: PolicyDraft) {
  const name = checkedName(draft.name);
  const { subjectType, subjectId, targetType, targetId, permission } = draft;
  if (!subjectId || !targetId) throw new Error('请选择授权主体和目标');
  return { name, subjectType, subjectId, targetType, targetId, permission };
}

// 设备名称、主机名都不要求唯一，授权时同时展示设备编号。
export function deviceLabel(d: Device) {
  const hostname = d.name === d.hostname ? '' : `（${d.hostname}）`;
  const state = { pending: ' · 待审批', disabled: ' · 已禁用', active: '' }[d.state];
  return `${d.name}${hostname}${state} · ${d.id.slice(0, 8)}`;
}
