import assert from 'node:assert/strict';
import test from 'node:test';

import {
  actionLabel,
  canTerminate,
  factLabel,
  identityId,
  identityOptions,
  reasonLabel,
  recordsPath,
  snapshot,
  stateLabel,
} from './records-model.ts';

const alice = 'a'.repeat(32);
const bob = 'b'.repeat(32);
const deleted = 'c'.repeat(32);

test('目录可按名称、完整选项和已删除对象的 ID 查询，同名时不猜测目标', () => {
  const names = identityOptions([
    { id: alice, name: 'alice' },
    { id: bob, name: 'bob' },
  ]);
  assert.equal(identityId('', names), undefined);
  assert.equal(identityId(' Alice ', names), alice);
  assert.equal(identityId(names[1].value, names), bob);
  assert.equal(identityId(deleted.toUpperCase(), names), deleted);
  const devices = identityOptions([
    { id: alice, name: 'lab' },
    { id: bob, name: 'lab' },
  ]);
  assert.throws(() => identityId('lab', devices), /同名/);
  assert.equal(identityId(devices[1].value, devices), bob);
  assert.throws(() => identityId('missing', []), /ID/);
});

test('按记录种类分开传递用户、设备、操作类型和时间范围，分页在服务端完成', () => {
  const filters = { personId: deleted, deviceId: bob, action: 'user.update', fromMs: 0, toMs: 1459 };
  const sessions = new URL(recordsPath('sessions', filters, 2, 10), 'https://desk.test');
  assert.equal(sessions.pathname, '/admin/sessions');
  assert.deepEqual(Object.fromEntries(sessions.searchParams), {
    userId: deleted,
    deviceId: bob,
    fromMs: '0',
    toMs: '1459',
    page: '2',
    pageSize: '10',
  });
  const audit = new URL(recordsPath('audit', filters, 3, 20), 'https://desk.test');
  assert.equal(audit.pathname, '/admin/audit-logs');
  assert.deepEqual(Object.fromEntries(audit.searchParams), {
    actorId: deleted,
    action: 'user.update',
    fromMs: '0',
    toMs: '1459',
    page: '3',
    pageSize: '20',
  });
  assert.equal(recordsPath('sessions', {}, 1, 10), '/admin/sessions?page=1&pageSize=10');
  assert.throws(() => recordsPath('audit', { fromMs: 100, toMs: 99 }, 1, 10), /时间/);
});

test('仅管理角色可以断开尚未结束的会话', () => {
  for (const role of ['admin', 'super_admin']) {
    for (const state of ['issued', 'reserved', 'established']) {
      assert.equal(canTerminate(role, state), true);
    }
    for (const state of ['ended', 'failed', 'unknown']) assert.equal(canTerminate(role, state), false);
  }
  for (const role of ['auditor', 'user', undefined]) assert.equal(canTerminate(role, 'established'), false);
});

test('中文审计名、状态、失败原因和原始快照可读，未知编码原样展示', () => {
  assert.equal(actionLabel('session.terminate'), '强制断开会话');
  assert.equal(actionLabel('device_group.remove'), '移出设备组成员');
  assert.equal(stateLabel('established'), '已建立');
  assert.equal(reasonLabel('LOST_CONTACT'), '失去联系');
  assert.equal(reasonLabel('REVOKED'), '授权已撤销');
  assert.equal(actionLabel('future.action'), 'future.action');
  assert.equal(snapshot('null'), '—');
  assert.equal(snapshot('{"enabled":false}'), '{\n  "enabled": false\n}');
  assert.equal(snapshot('<label>'), '<label>');
});

test('安全桌面访问的审计名和会话事实的类型名可读，未知类型原样展示', () => {
  assert.equal(actionLabel('device.secure_desktop'), '修改安全桌面访问');
  assert.equal(factLabel('SECURE_DESKTOP_ENTERED'), '进入安全桌面');
  assert.equal(factLabel('SECURE_DESKTOP_LEFT'), '离开安全桌面');
  assert.equal(factLabel('LOGON'), '远控期间登录');
  assert.equal(factLabel('FUTURE_FACT'), 'FUTURE_FACT');
});
