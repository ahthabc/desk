import assert from 'node:assert/strict';
import { randomBytes } from 'node:crypto';

export async function testDevices(page, { username, groupName, headers }, deviceId, enroll) {
  const button = (name, scope = page) => scope.getByRole('button', { name, exact: true });
  const row = (text, scope = page) =>
    scope.locator('tbody tr').filter({
      has: page.getByText(text, { exact: true }),
    });
  const dialog = page.locator('.ant-modal-content');
  const drawer = page.locator('.ant-drawer-content');
  async function submit(name) {
    await button(name, dialog).click();
    await dialog.waitFor({ state: 'hidden' });
  }
  async function select(field, value) {
    await field.fill(value);
    await page.locator('.ant-select-item-option:visible').filter({ hasText: value }).click();
  }
  async function savePolicy(method, label) {
    const [response] = await Promise.all([
      page.waitForResponse((r) =>
        r.request().method() === method && r.url().includes('/api/admin/policies'),
      ),
      submit(label),
    ]);
    assert.equal(response.status(), 200);
    return (await response.json()).data;
  }
  async function checkGrants(expected) {
    const response = await page.request.get('/api/client/devices', { headers });
    assert.equal(response.status(), 200);
    const { items, total } = (await response.json()).data;
    assert.equal(total, expected.length);
    assert.deepEqual(items.map(({ id, permission }) => [id, permission]).sort(), expected.sort());
  }
  async function checkDenied(id, permission) {
    const response = await page.request.post('/api/client/sessions', {
      headers,
      data: { deviceId: id, permission, controllerPubkey: randomBytes(32).toString('hex') },
    });
    assert.equal(response.status(), 403);
    const body = await response.json();
    assert.equal(body.message, 'NOT_AUTHORIZED');
    assert.equal(body.data, null);
  }

  const registration = await page.request.post('/api/client/register-device', {
    headers,
    data: { hostname: 'Login-Mac', os: 'macOS', publicKey: randomBytes(32).toString('hex') },
  });
  assert.equal(registration.status(), 200);
  await page.goto('/devices?pending=1');
  const desktop = row('Login-Mac');
  await desktop.getByText('离线').waitFor();
  await desktop.getByText('未知', { exact: true }).waitFor();
  await button('详情', desktop).click();
  await dialog.getByText('客户端登录').waitFor();
  await dialog.getByText('远程控制', { exact: true }).waitFor();
  assert.equal(await dialog.getByText('安全桌面访问').count(), 0, '客户端登录的设备不提供安全桌面访问');
  await dialog.locator('.ant-modal-close').click();
  await button('删除', desktop).click();
  await submit('删除');
  await desktop.waitFor({ state: 'detached' });
  const pending = row('Lab-Mac');
  await pending.getByText('待审批').waitFor();
  await button('详情', pending).click();
  await dialog.getByText('设备公钥').waitFor();
  await dialog.locator('.ant-modal-close').click();
  await button('批准', pending).click();
  await submit('批准');
  await pending.waitFor({ state: 'detached' });
  await page.locator('.toolbar .ant-select').click();
  await page.locator('.ant-select-item-option').getByText('全部状态').click();
  await pending.getByText('已启用').waitFor();
  assert.equal(new URL(page.url()).searchParams.has('pending'), false);
  await button('改名', pending).click();
  await dialog.getByLabel('设备名称').fill('Lab-Desk');
  await submit('保存');
  const device = row('Lab-Desk');
  await button('禁用', device).click();
  await submit('禁用');
  await device.getByText('已禁用').waitFor();
  await button('启用', device).click();
  await submit('启用');
  await device.getByText('已启用').waitFor();

  await page.goto('/device-groups');
  await button('新建设备组').click();
  await dialog.getByLabel('组名').fill('Lab Group');
  await submit('创建');
  const group = row('Lab Group');
  await button('成员', group).click();
  await select(drawer.getByRole('combobox'), 'Lab-Desk');
  await button('添加成员', drawer).click();
  await submit('确认添加');
  const member = row('Lab-Desk', drawer);
  await member.waitFor();

  await page.goto('/tokens');
  await button('创建令牌').click();
  await select(dialog.getByRole('combobox'), 'Lab Group');
  await dialog.getByLabel('可用次数').fill('2');
  await button('创建', dialog).click();
  await dialog.getByText('入网令牌已创建').waitFor();
  const secret = await dialog.locator('code').innerText();
  assert.ok(/^[\w-]{43}$/.test(secret), '应显示新生成的令牌');
  await submit('已保存，关闭');
  const token = row('Lab Group');
  await token.getByText('0 / 2').waitFor();
  assert.ok(!(await page.locator('body').innerText()).includes(secret), '令牌明文应在关闭对话框后移除');
  const enrolled = await enroll('Token-Mac', secret);
  assert.equal(enrolled.state, 'active');
  await page.reload();
  await token.getByText('1 / 2').waitFor();
  const windows = await enroll('Token-Win', secret, 'windows');
  assert.equal(windows.state, 'active');
  await page.reload();
  await token.getByText('2 / 2').waitFor();
  await button('撤销', token).click();
  await submit('确认撤销');
  await token.getByText('已撤销').waitFor();
  await checkGrants([]);
  for (const permission of ['view', 'control']) await checkDenied(enrolled.deviceId, permission);

  await page.goto('/policies');
  await button('新建策略').click();
  await dialog.getByLabel('策略名称').fill('实验室访问');
  await dialog.getByText('用户组', { exact: true }).click();
  await select(dialog.locator('#subject'), groupName);
  await dialog.getByText('设备组', { exact: true }).click();
  await select(dialog.locator('#target'), 'Lab Group');
  const created = await savePolicy('POST', '创建');
  const policy = row('实验室访问');
  await policy.getByText('仅查看').waitFor();
  await checkGrants([
    [deviceId, 'view'],
    [enrolled.deviceId, 'view'],
    [windows.deviceId, 'view'],
  ]);
  await checkDenied(enrolled.deviceId, 'control');
  await button('编辑', policy).click();
  await dialog.getByText('用户', { exact: true }).click();
  await select(dialog.locator('#subject'), username);
  await dialog.getByText('设备', { exact: true }).click();
  await button('保存', dialog).click();
  await dialog.getByText('请选择授权主体和目标').waitFor();
  await select(dialog.locator('#target'), 'Lab-Desk');
  await dialog.getByText('完全控制', { exact: true }).click();
  const updated = await savePolicy('PUT', '保存');
  await policy.getByText('完全控制').waitFor();
  await checkGrants([[deviceId, 'control']]);
  await checkDenied(enrolled.deviceId, 'view');
  await button('详情', policy).click();
  await dialog.getByText(/Lab-Desk/).waitFor();
  await dialog.locator('.ant-modal-close').click();

  await page.goto('/devices');
  await button('删除', device).click();
  await button('删除', dialog).click();
  await dialog.getByText('设备仍被策略引用').waitFor();
  await submit('取消');
  await page.goto('/policies');
  await button('删除', policy).click();
  await submit('确认删除');
  await policy.waitFor({ state: 'detached' });
  await checkGrants([]);
  for (const permission of ['view', 'control']) await checkDenied(deviceId, permission);
  console.log('OK Desktop grants and direct ticket denials before, during and after policy changes');

  await page.goto('/device-groups');
  await button('成员', group).click();
  for (const item of [member, row('Token-Mac', drawer), row('Token-Win', drawer)]) {
    await button('移除', item).click();
    await submit('确认移除');
    await item.waitFor({ state: 'detached' });
  }
  await drawer.locator('.ant-drawer-close').click();
  await button('删除', group).click();
  await submit('确认删除');
  await group.waitFor({ state: 'detached' });
  await page.goto('/devices');
  const win = row('Token-Win');
  await button('详情', win).click();
  const detail = page.getByRole('dialog', { name: '设备详情' });
  const secure = detail.locator('tr').filter({ hasText: '安全桌面访问' });
  await secure.getByText('已关闭').waitFor();
  for (const [label, after] of [
    ['开启', '后台已开启，设备离线或版本较旧'],
    ['关闭', '已关闭'],
  ]) {
    await button(label, secure).click();
    const confirm = page.getByRole('dialog', { name: label + '安全桌面访问' });
    const [response] = await Promise.all([
      page.waitForResponse((r) => r.url().includes('/secure-desktop')),
      button(label + '安全桌面访问', confirm).click(),
    ]);
    assert.equal(response.status(), 200);
    await confirm.waitFor({ state: 'hidden' });
    await secure.getByText(after).waitFor();
  }
  await detail.locator('.ant-modal-close').click();
  console.log('OK Secure desktop access toggle for a Windows service device');
  for (const item of [device, row('Token-Mac'), win]) {
    await button('删除', item).click();
    await submit('删除');
    await item.waitFor({ state: 'detached' });
  }
  console.log('OK Device lifecycle, group membership, enrollment token and policy changes');
  return { created, updated };
}
