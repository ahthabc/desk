import assert from 'node:assert/strict';
import test from 'node:test';

import { canChangeMember, eligibleMembers, groupName, userRequest } from './users-access.ts';

const user = { id: 'u', username: 'alice', role: 'user', disabled: false };
const staff = ['auditor', 'admin', 'super_admin'].map((role) => ({
  ...user,
  id: role,
  username: role,
  role,
}));
const device = { id: 'd', name: 'desk', hostname: 'lab' };
const form = { username: ' Alice ', role: 'user', password: ' 口令口令 ' };

test('管理用户时同时校验原角色和新角色', () => {
  for (const account of staff) {
    for (const action of ['edit', 'delete', 'disable', 'enable', 'password', 'totp']) {
      assert.throws(() => userRequest('admin', action, account, form), /权限/);
      assert.throws(() => userRequest('auditor', action, user, form), /权限/);
    }
    const promoted = { ...form, role: account.role };
    assert.throws(() => userRequest('admin', 'create', undefined, promoted), /权限/);
    assert.throws(() => userRequest('admin', 'edit', user, promoted), /权限/);
    assert.deepEqual(userRequest('super_admin', 'edit', user, promoted).body, {
      role: account.role,
    });
  }
  assert.throws(() => userRequest('auditor', 'create', undefined, form), /权限/);
  assert.throws(() => userRequest(undefined, 'delete', user, form), /权限/);
});

test('创建规范化账号，密码保留空白并按 UTF-8 字节数校验', () => {
  assert.deepEqual(userRequest('admin', 'create', undefined, form), {
    path: '/admin/users',
    method: 'POST',
    body: { username: 'alice', role: 'user', password: form.password },
  });
  for (const password of ['中'.repeat(3), '中'.repeat(43)]) {
    assert.throws(() => userRequest('admin', 'password', user, { ...form, password }), /字节/);
  }
  for (const username of ['ab', 'a'.repeat(65), 'a b', 'name@desk']) {
    assert.throws(() => userRequest('admin', 'create', undefined, { ...form, username }), /用户名/);
  }
});

test('只提交操作需要的字段，避免编辑时覆盖他人变更或误发密码', () => {
  assert.throws(() => userRequest('admin', 'edit', user, form), /修改/);
  assert.deepEqual(userRequest('admin', 'edit', user, { ...form, username: 'alice2' }), {
    path: '/admin/users/u',
    method: 'PATCH',
    body: { username: 'alice2' },
  });
  assert.deepEqual(userRequest('admin', 'disable', user, form).body, { disabled: true });
  assert.deepEqual(userRequest('admin', 'enable', { ...user, disabled: true }, form).body, {
    disabled: false,
  });
  assert.deepEqual(userRequest('admin', 'password', user, form), {
    path: '/admin/users/u/reset-password',
    method: 'POST',
    body: { password: form.password },
  });
  assert.deepEqual(userRequest('admin', 'totp', user, form), {
    path: '/admin/users/u/reset-totp',
    method: 'POST',
  });
  assert.deepEqual(userRequest('admin', 'delete', user, form), {
    path: '/admin/users/u',
    method: 'DELETE',
  });
});

test('用户组与设备组的成员变更均按当前角色授权，排除其他页已加入的成员', () => {
  const members = Array.from({ length: 103 }, (_, n) => ({ ...user, id: String(n) }));
  const people = [user, ...staff, members[102]];
  assert.deepEqual(eligibleMembers('admin', people, members), [user]);
  assert.deepEqual(eligibleMembers('super_admin', people, members), [user, ...staff]);
  assert.deepEqual(eligibleMembers('admin', [device, { ...device, id: 'd2' }], [device]), [
    { ...device, id: 'd2' },
  ]);
  assert.equal(canChangeMember('admin', device), true);
  for (const account of staff) assert.equal(canChangeMember('admin', account), false);
  for (const actor of ['auditor', 'user', undefined]) {
    for (const member of [...people, device]) assert.equal(canChangeMember(actor, member), false);
  }
});

test('组名按 Unicode 码点限制长度', () => {
  const name = '🖥'.repeat(128);
  assert.equal(groupName(' ' + name + ' '), name);
  for (const bad of [' ', 'a\0b', name + '!']) assert.throws(() => groupName(bad), /组名/);
});
