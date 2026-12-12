import assert from 'node:assert/strict';
import { seedEstablishedSession } from './records.mjs';

export async function testRoles(page, password, login, dir) {
  const button = (name, scope = page) => scope.getByRole('button', { name, exact: true });
  const nav = page.getByRole('navigation', { name: '主要功能' });
  const modal = page.locator('.ant-modal-content');
  const row = (name) => page.locator('tbody tr').filter({ has: page.getByText(name, { exact: true }) });
  const heading = (name) => page.getByRole('heading', { level: 1, name, exact: true }).waitFor();

  // 只在本次临时实例内关闭强制 TOTP，验证已绑定和未绑定账号的两条路径。
  await page.goto('/settings');
  await heading('系统设置');
  const toggle = page.getByRole('switch');
  await page.locator('[role=switch][aria-checked=true]').waitFor();
  await toggle.click();
  await button('确认关闭').click();
  await page.getByText('登录设置已更新').waitFor();
  await page.reload();
  await page.locator('[role=switch][aria-checked=false]:enabled').waitFor();

  await page.goto('/users');
  for (const [name, role] of [
    ['manager', '管理员'],
    ['reviewer', '审计员'],
    ['member', '普通用户'],
  ]) {
    await button('新建用户').click();
    await modal.getByLabel('用户名', { exact: true }).fill(name);
    await modal.getByLabel('初始密码', { exact: true }).fill(password);
    if (role !== '普通用户') {
      await modal.locator('.ant-select').click();
      await page.locator('.ant-select-item-option:visible').getByText(role, { exact: true }).click();
    }
    await button('创建', modal).click();
    await row(name).getByText(role, { exact: true }).waitFor();
    await modal.waitFor({ state: 'hidden' });
  }
  assert.equal(await nav.getByRole('link').count(), 10);
  await button('退出登录').click();
  await login('member');
  await page.getByText('没有后台访问权限').waitFor();

  for (const name of ['manager', 'reviewer']) {
    // 管理员写入后会重新判定所有会话的权限，因此等管理员完成操作后再预置。
    const active = name === 'reviewer' ? seedEstablishedSession(dir, 'Review-Mac') : null;
    const [response] = await Promise.all([
      page.waitForResponse((r) => r.url().endsWith('/api/auth/login')),
      login(name),
    ]);
    await heading('概览');
    assert.equal(await nav.getByRole('link').count(), 9);
    assert.equal(await nav.getByText('系统设置').count(), 0);
    const { accessToken } = (await response.json()).data;
    const headers = { Authorization: 'Bearer ' + accessToken };
    const settings = await page.request.get('/api/admin/settings', { headers });
    assert.equal(settings.status(), 403);
    const unauthorized = await page.request.post('/api/admin/users', {
      headers,
      data: { username: 'bad-role', password, role: name === 'manager' ? 'admin' : 'user' },
    });
    assert.equal(unauthorized.status(), 403);
    // page.goto 会轮换令牌，直接请求需在本次登录令牌仍有效时验证角色权限。
    if (active) {
      const denied = await page.request.post(`/api/admin/sessions/${active.id}/terminate`, { headers });
      assert.equal(denied.status(), 403);
    }
    await page.goto('/settings');
    await heading('概览');
    assert.equal(new URL(page.url()).pathname, '/overview');
    await nav.getByRole('link', { name: '用户', exact: true }).click();
    await row('reviewer').waitFor();
    assert.equal(await button('编辑', row('reviewer')).count(), 0);
    assert.equal(await button('编辑', row('member')).count(), name === 'manager' ? 1 : 0);
    if (name === 'manager') {
      await button('禁用', row('member')).click();
      await button('确认禁用', modal).click();
      await row('member').getByText('已禁用').waitFor();
    } else {
      await row('member').getByText('已禁用').waitFor();
      for (const [title, write] of [
        ['用户', '新建用户'],
        ['用户组', '新建用户组'],
        ['设备组', '新建设备组'],
        ['入网令牌', '创建令牌'],
        ['授权策略', '新建策略'],
        ['设备', '批准'],
      ]) {
        await nav.getByRole('link', { name: title, exact: true }).click();
        await heading(title);
        await page.locator('.panel .ant-table').waitFor();
        assert.equal(await button(write).count(), 0);
      }
      await row('Lab-Mac').waitFor();
      assert.equal(await button('批准').count(), 0);
      assert.equal(await button('详情').count(), 1);

      await nav.getByRole('link', { name: '操作日志', exact: true }).click();
      await heading('操作日志');
      const change = row('更新用户').filter({ has: page.getByText('manager', { exact: true }) });
      await button('详情', change).click();
      await modal.getByText(/"disabled": true/).waitFor();
      await modal.locator('.ant-modal-close').click();

      await nav.getByRole('link', { name: '会话记录', exact: true }).click();
      await heading('会话记录');
      const session = row(active.deviceName);
      await session.getByText('已建立', { exact: true }).waitFor();
      assert.equal(await button('强制断开').count(), 0);
      await button('详情', session).click();
      await modal.getByText(active.id, { exact: true }).waitFor();
      await modal.locator('.ant-modal-close').click();
    }
    await button('退出登录').click();
    await heading('登录管理后台');
  }
  console.log('OK Settings persistence, role-specific navigation, mutations and API denials');
}
