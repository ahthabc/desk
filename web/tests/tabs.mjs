import assert from 'node:assert/strict';

export async function testTabs(page, password) {
  const context = page.context();
  const other = await context.newPage();
  const button = (target, name) => target.getByRole('button', { name, exact: true });
  const title = (target, name) => target.getByRole('heading', { level: 1, name, exact: true }).waitFor();
  async function login(target, account) {
    await target.goto('/login');
    await target.getByLabel('用户名', { exact: true }).fill(account);
    await target.getByLabel('密码', { exact: true }).fill(password);
    await target.getByLabel('密码', { exact: true }).press('Enter');
    await title(target, '概览');
    await target.getByText('待审批设备', { exact: true }).waitFor();
  }
  try {
    await login(page, 'manager');
    await other.goto('/users');
    await other.getByText('当前账号').waitFor();
    // 第二个标签刷新了 Cookie，首个标签的旧访问令牌应能无感续期。
    await page.getByRole('link', { name: '用户', exact: true }).click();
    await page.getByText('当前账号').waitFor();
    await login(other, 'reviewer');
    await title(page, '登录管理后台');
    assert.equal(await page.locator('nav a').count(), 0);
    await other.reload();
    await other.getByText('审计员', { exact: true }).waitFor();

    // 只中断临时服务上的首次注销请求。重新加载不能再次显示受保护的数据。
    await other.route('**/api/auth/logout', (route) => route.abort(), { times: 1 });
    await button(other, '退出登录').click();
    await button(other, '重试退出').waitFor();
    await other.goto('/users');
    await button(other, '重试退出').click();
    await title(other, '登录管理后台');
    assert.ok(!(await context.cookies()).some((c) => c.name === 'desk_refresh'));
    await other.reload();
    await title(other, '登录管理后台');
  } finally {
    await other.close();
  }
  console.log('OK Cross-tab account change, cookie renewal and retry after lost sign-out');
}
