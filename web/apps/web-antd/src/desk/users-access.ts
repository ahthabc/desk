export const roleLabels = {
  user: '普通用户',
  auditor: '审计员',
  admin: '管理员',
  super_admin: '超级管理员',
};

export type Role = keyof typeof roleLabels;
type Actor = Role | undefined;

export interface User {
  id: string;
  username: string;
  role: Role;
  disabled: boolean;
}

export type Member = User | { id: string; name: string; hostname: string };

export function canManage(actor: Actor) {
  return actor === 'admin' || actor === 'super_admin';
}

export function canManageUser(actor: Actor, role: Role) {
  return actor === 'super_admin' || (actor === 'admin' && role === 'user');
}

export function canChangeMember(actor: Actor, member: Member) {
  return 'username' in member ? canManageUser(actor, member.role) : canManage(actor);
}

export function eligibleMembers(actor: Actor, candidates: Member[], members: Member[]) {
  const existing = new Set(members.map((m) => m.id));
  return candidates.filter((m) => !existing.has(m.id) && canChangeMember(actor, m));
}

export function groupName(raw: string) {
  const name = raw.trim();
  if (!name || [...name].length > 128) throw new Error('组名需为 1 到 128 个字符');
  if (name.includes('\0')) throw new Error('组名不能包含空字符');
  return name;
}

export type UserAction = 'create' | 'edit' | 'password' | 'totp' | 'enable' | 'disable' | 'delete';

interface UserRequest {
  path: string;
  method: 'POST' | 'PATCH' | 'DELETE';
  body?: object;
}

function validPassword(password: string) {
  const length = new TextEncoder().encode(password).length;
  if (length < 12 || length > 128) throw new Error('密码需为 12 到 128 字节');
  return password;
}

export function userRequest(
  actor: Actor,
  action: UserAction,
  target: User | undefined,
  fields: { username: string; role: Role; password: string },
): UserRequest {
  const base = '/admin/users';
  if (target && !canManageUser(actor, target.role)) throw new Error('没有权限管理该用户');
  if (action === 'create' || action === 'edit') {
    const { role } = fields;
    if (!canManageUser(actor, role)) throw new Error('没有权限分配该角色');
    const username = fields.username.trim().toLowerCase();
    if (!/^[a-z0-9_.-]{3,64}$/.test(username)) {
      throw new Error('用户名需为 3 到 64 位，仅支持英文字母、数字、下划线、点和短横线');
    }
    if (action === 'create') {
      return {
        path: base,
        method: 'POST',
        body: { username, role, password: validPassword(fields.password) },
      };
    }
    if (!target) throw new Error('未选择用户');
    const body: Partial<Pick<User, 'username' | 'role'>> = {};
    if (target.username !== username) body.username = username;
    if (target.role !== role) body.role = role;
    // 服务端每次 PATCH 都会让该账号的旧登录凭据失效。
    if (!Object.keys(body).length) throw new Error('请先修改用户名或角色');
    return { path: `${base}/${target.id}`, method: 'PATCH', body };
  }
  if (!target) throw new Error('未选择用户');
  const path = `${base}/${target.id}`;
  switch (action) {
    case 'password':
      return {
        path: `${path}/reset-password`,
        method: 'POST',
        body: { password: validPassword(fields.password) },
      };
    case 'totp':
      return { path: `${path}/reset-totp`, method: 'POST' };
    case 'enable':
    case 'disable':
      return { path, method: 'PATCH', body: { disabled: action === 'disable' } };
    case 'delete':
      return { path, method: 'DELETE' };
  }
}
