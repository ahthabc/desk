import assert from 'node:assert/strict';
import { randomBytes } from 'node:crypto';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';

export function seedEstablishedSession(dir, deviceName) {
  // 在本次验收的临时数据库里模拟一条已建立的会话。会话快照独立于现有用户和设备。
  const [id, userId, deviceId] = Array.from({ length: 3 }, () => randomBytes(16).toString('hex'));
  const db = new DatabaseSync(join(dir, 'data/desk.db'));
  const now = Date.now();
  try {
    db.prepare(
      `INSERT INTO sessions
      (id, user_id, username, device_id, device_name, permission, controller_ip, state, path,
       issued_at_ms, reserved_at_ms, started_at_ms)
      VALUES (?, ?, 'former-user', ?, ?, 'control', '192.0.2.20', 'established',
              'direct', ?, ?, ?)`,
    ).run(id, userId, deviceId, deviceName, now - 3000, now - 2000, now - 1000);
  } finally {
    db.close();
  }
  return { id, userId, deviceId, deviceName };
}

export async function testRecords(page, dir, { created, updated }) {
  const { id, userId, deviceId, deviceName } = seedEstablishedSession(dir, 'Archive-Mac');
  const button = (name, scope = page) => scope.getByRole('button', { name, exact: true });
  const dialog = page.locator('.ant-modal-content');
  const combo = (name) => page.getByRole('combobox', { name, exact: true });
  const row = (text) => page.locator('tbody tr').filter({ has: page.getByText(text, { exact: true }) });
  async function query(path) {
    const [response] = await Promise.all([
      page.waitForResponse((r) => new URL(r.url()).pathname === '/api/admin/' + path),
      button('查询').click(),
    ]);
    assert.equal(response.status(), 200);
    return new URL(response.url()).searchParams;
  }

  await page.goto('/sessions');
  const session = row(deviceName);
  await session.getByText('已建立').waitFor();
  await combo('发起人').fill(userId);
  await combo('目标设备').fill(deviceId);
  const sessionQuery = await query('sessions');
  assert.equal(sessionQuery.get('userId'), userId);
  assert.equal(sessionQuery.get('deviceId'), deviceId);
  await button('详情', session).click();
  await dialog.getByText(id).waitFor();
  await dialog.getByText(userId).waitFor();
  await dialog.getByText(deviceId).waitFor();
  await dialog.getByText('控制', { exact: true }).waitFor();
  await dialog.getByText('直连', { exact: true }).waitFor();
  await dialog.getByText('192.0.2.20').waitFor();
  await dialog.locator('.ant-modal-close').click();
  await button('强制断开', session).click();
  await button('取消', dialog).click();
  await session.getByText('已建立').waitFor();
  await button('强制断开', session).click();
  await button('确认断开', dialog).click();
  await session.getByText('授权已撤销').waitFor();
  assert.equal(await button('强制断开', session).count(), 0);
  await button('详情', session).click();
  await dialog.getByText('REVOKED', { exact: true }).waitFor();
  await dialog.getByText('尚未上报').waitFor();
  await dialog.locator('.ant-modal-close').click();

  await page.goto('/audit-logs');
  await combo('操作人').fill('admin');
  await page.locator('.ant-select-item-option:visible').filter({ hasText: 'admin' }).first().click();
  await combo('操作类型').fill('强制断开会话');
  await page.locator('.ant-select-item-option:visible').filter({ hasText: '强制断开会话' }).click();
  const auditQuery = await query('audit-logs');
  assert.match(auditQuery.get('actorId'), /^[a-f0-9]{32}$/);
  assert.equal(auditQuery.get('action'), 'session.terminate');
  const event = row(id);
  await event.getByText('强制断开会话').waitFor();
  await button('详情', event).click();
  await dialog.getByText(/established/).waitFor();
  await dialog.getByText(/REVOKED/).waitFor();
  await dialog.locator('.ant-modal-close').click();
  assert.equal(created.createdBy, auditQuery.get('actorId'));
  for (const [label, action, before, after] of [
    ['新建授权策略', 'policy.create', null, created],
    ['修改授权策略', 'policy.update', created, updated],
    ['删除授权策略', 'policy.delete', updated, null],
  ]) {
    await combo('操作类型').fill(label);
    await page.locator('.ant-select-item-option:visible').filter({ hasText: label }).click();
    const params = await query('audit-logs');
    assert.equal(params.get('actorId'), created.createdBy);
    assert.equal(params.get('action'), action);
    const change = row(created.id).filter({ has: page.getByText(label, { exact: true }) });
    await change.getByText('admin', { exact: true }).waitFor();
    await change.getByText('127.0.0.1', { exact: true }).waitFor();
    await button('详情', change).click();
    await dialog.getByText(action, { exact: true }).waitFor();
    const values = await dialog.locator('pre').allTextContents();
    assert.deepEqual(values.map((v) => (v === '—' ? null : JSON.parse(v))), [before, after]);
    await dialog.locator('.ant-modal-close').click();
  }
  console.log('OK Session filters, termination and exact policy creation, update and deletion snapshots');
}
