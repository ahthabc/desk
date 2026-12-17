import assert from 'node:assert/strict';
import test from 'node:test';

import * as admin from './devices-admin.ts';
import { canManage } from './users-access.ts';

test('管理操作仅对已登录的管理员及超级管理员开放', () => {
  for (const role of ['admin', 'super_admin']) {
    assert.equal(canManage(role), true);
  }
  for (const role of ['auditor', 'user', undefined]) {
    assert.equal(canManage(role), false);
  }
});

test('待审批筛选在分页前应用，并可结合主机名、显示名或设备编号搜索', () => {
  const rows = Array.from({ length: 101 }, (_, i) => ({
    id: 'device' + i,
    hostname: 'lab-pc',
    name: '工作站',
    state: i === 100 ? 'pending' : 'active',
  }));
  for (const keyword of [' LAB ', '工作', 'device100', '']) {
    assert.deepEqual(admin.filterDevices(rows, 'pending', keyword), [rows[100]]);
  }
  assert.deepEqual(admin.filterDevices(rows, 'pending', 'device0'), []);
  assert.equal(admin.filterDevices(rows, 'all', '').length, 101);
});

test('不同设备状态只允许相应的转换', () => {
  assert.equal(admin.stateAction.pending, 'approve');
  assert.equal(admin.stateAction.active, 'disable');
  assert.equal(admin.stateAction.disabled, 'enable');
});

test('远控开关区分开启、关闭与未上报，旧客户端不会显示为关闭', () => {
  assert.equal(admin.remoteControlLabel(true), '已开启');
  assert.equal(admin.remoteControlLabel(false), '已关闭');
  assert.equal(admin.remoteControlLabel(null), '未知');
  assert.equal(admin.remoteControlLabel(undefined), '未知');
});

test('只标记明确被拒绝的 macOS 权限，未知和不适用不会误报', () => {
  const status = { macosAccessibility: 'unknown', macosScreenRecording: 'unknown' };
  assert.deepEqual(admin.missingPermissions(status), []);
  status.macosAccessibility = 'denied';
  assert.deepEqual(admin.missingPermissions(status), ['辅助功能']);
  status.macosScreenRecording = 'denied';
  assert.deepEqual(admin.missingPermissions(status), ['屏幕录制', '辅助功能']);
  status.macosAccessibility = 'granted';
  assert.deepEqual(admin.missingPermissions(status), ['屏幕录制']);
});

test('设备和策略名称先去空格，限制为 128 字节并拒绝空字符', () => {
  const boundary = '机'.repeat(42) + '01';
  assert.equal(admin.checkedName(' ' + boundary + ' '), boundary);
  for (const invalid of [' ', 'ab\0cd', boundary + '2']) {
    assert.throws(() => admin.checkedName(invalid));
  }
});

test('令牌到期和用完次数即不可用，已撤销的状态优先展示', () => {
  const token = { expiresAtMs: 100, maxUses: 2, uses: 1, revoked: false };
  assert.equal(admin.tokenState(token, 99), 'available');
  assert.equal(admin.tokenState(token, 100), 'expired');
  assert.equal(admin.tokenState({ ...token, uses: 2 }, 99), 'exhausted');
  assert.equal(admin.tokenState({ ...token, revoked: true }, 100), 'revoked');
});

test('创建令牌发送毫秒时间，可不指定设备组，拦截无效次数和过去时间', () => {
  const body = { maxUses: 2, groupId: 'group', expiresAtMs: 110 };
  assert.deepEqual(admin.tokenPayload(body, 100), body);
  assert.equal(admin.tokenPayload({ ...body, groupId: undefined }, 100).groupId, '');
  for (const maxUses of [0, -1, 1.5, null, Number.MAX_SAFE_INTEGER + 1]) {
    assert.throws(() => admin.tokenPayload({ ...body, maxUses }, 100));
  }
  for (const expiresAtMs of [99, 100, undefined, NaN]) {
    assert.throws(() => admin.tokenPayload({ ...body, expiresAtMs }, 100));
  }
});

test('编辑策略仅回传六个可写字段，切换类型清空引用后不允许提交', () => {
  const body = {
    name: '运维访问',
    subjectType: 'user_group',
    subjectId: 'ops',
    targetType: 'device_group',
    targetId: 'lab',
    permission: 'control',
  };
  assert.deepEqual(
    admin.policyPayload({
      ...body,
      name: ' 运维访问 ',
      id: 'p',
      createdBy: 'admin',
    }),
    body,
  );
  assert.throws(() => admin.policyPayload({ ...body, subjectType: 'user', subjectId: undefined }));
  assert.throws(() => admin.policyPayload({ ...body, targetType: 'device', targetId: '' }));
});

test('授权时同名设备可按编号区分，且能辨认禁用、待审批、已改名的设备', () => {
  const first = { id: '1', state: 'disabled', name: '主机', hostname: 'lab-pc' };
  const second = { ...first, id: '2', state: 'pending' };
  assert.match(admin.deviceLabel(first), /主机.*lab-pc/);
  assert.match(admin.deviceLabel(first), /已禁用/);
  assert.match(admin.deviceLabel(second), /待审批/);
  assert.notEqual(admin.deviceLabel(first), admin.deviceLabel({ ...first, id: '2' }));
});

test('安全桌面访问只对独立服务入网的 Windows 设备开放', () => {
  for (const method of ['approval', 'token']) {
    assert.equal(admin.secureDesktopCapable({ os: 'windows', method }), true);
  }
  assert.equal(admin.secureDesktopCapable({ os: 'windows', method: 'desktop' }), false);
  assert.equal(admin.secureDesktopCapable({ os: 'macos', method: 'token' }), false);
});

test('在线的是客户端本机设备时，没有安全桌面访问', () => {
  // 经待审批流程登记的旧客户端，登记方式与独立服务相同，只有在线状态能区分。
  const own = { os: 'windows', method: 'approval', desktopClient: true };
  assert.equal(admin.secureDesktopCapable(own), false);
  assert.equal(admin.secureDesktopCapable({ ...own, desktopClient: false }), true);
});

test('安全桌面访问的状态区分后台开关和被控端是否支持', () => {
  const label = (secureDesktopAccess, supportsSecureDesktop) =>
    admin.secureDesktopLabel({ secureDesktopAccess, supportsSecureDesktop });
  assert.equal(label(false, true), '已关闭');
  assert.equal(label(false, undefined), '已关闭');
  assert.equal(label(true, true), '已生效');
  // 本机没有开关：不支持只可能是被控端版本太旧。
  assert.equal(label(true, false), '后台已开启，被控端版本不支持');
  assert.equal(label(true, undefined), '后台已开启，设备离线');
});

test('调阅日志只对在线且版本支持的设备开放，否则说明原因', () => {
  const block = (online, state, serviceLog) => admin.serviceLogBlock({ online, state, serviceLog });
  assert.equal(block(true, 'active', true), '');
  assert.equal(block(false, 'active', undefined), '设备离线');
  assert.equal(block(false, 'disabled', undefined), '设备离线');
  // 待审批的设备已连上信令，但还不提供任何服务。
  assert.equal(block(true, 'pending', undefined), '设备待审批');
  assert.equal(block(true, 'active', undefined), '被控端版本不支持');
});

test('调阅到的日志按行显示，没有内容时给出说明', () => {
  assert.equal(admin.serviceLogText(['first', 'second']), 'first\nsecond');
  assert.equal(admin.serviceLogText([]), '被控端没有记录');
});
