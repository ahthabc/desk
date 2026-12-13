import assert from 'node:assert/strict';
import { otp } from './fixture.mjs';

export async function withTestUser(page, password, run) {
  const button = (name, scope = page) => scope.getByRole('button', { name, exact: true });
  const row = (name, scope = page) =>
    scope.locator('tbody tr').filter({
      has: page.getByText(name, { exact: true }),
    });
  const dialog = page.locator('.ant-modal-content');
  const field = (name) => dialog.getByLabel(name, { exact: true });
  async function submit(name) {
    await button(name, dialog).click();
    await dialog.waitFor({ state: 'hidden' });
  }

  await page.goto('/users');
  await button('新建用户').click();
  await field('用户名').fill('Desk-member');
  await field('初始密码').fill('short');
  await button('创建', dialog).click();
  await dialog.getByText('密码需为 12 到 128 字节').waitFor();
  await field('初始密码').fill(password);
  await submit('创建');

  await button('编辑', row('desk-member')).click();
  const username = 'desk-edited';
  const newPassword = password + '2';
  await field('用户名').fill(username);
  await submit('保存');
  const user = row(username);
  await user.getByText('普通用户').waitFor();
  for (const [name, path] of [
    ['重置密码', 'reset-password'],
    ['重置 TOTP', 'reset-totp'],
  ]) {
    await button(name, user).click();
    if (path === 'reset-password') await field('新密码').fill(newPassword);
    const [response] = await Promise.all([
      page.waitForResponse((r) => r.request().method() === 'POST' && r.url().endsWith('/' + path)),
      submit('确认重置'),
    ]);
    assert.equal(response.status(), 200);
  }
  await button('禁用', user).click();
  await submit('确认禁用');
  await user.getByText('已禁用').waitFor();
  await button('启用', user).click();
  await submit('确认启用');
  await user.getByText('已启用').waitFor();

  await page.goto('/user-groups');
  await button('新建用户组').click();
  await field('组名').fill('临时用户组');
  await submit('创建');
  await button('编辑', row('临时用户组')).click();
  const groupName = '运维用户组';
  await field('组名').fill(groupName);
  await submit('保存');
  const group = row(groupName);
  await button('成员', group).click();
  const drawer = page.locator('.ant-drawer-content');
  const picker = drawer.getByRole('combobox', { name: '选择成员' });
  await picker.click();
  await picker.fill(username);
  await page.locator('.ant-select-item-option').filter({ hasText: username }).click();
  await button('添加成员', drawer).click();
  await submit('确认添加');
  const member = row(username, drawer);
  await member.waitFor();

  // 用刚创建的普通用户登录桌面接口，后台页面保持管理员身份。
  async function authenticate(path, data) {
    const response = await page.request.post('/api/auth/' + path, { data });
    assert.equal(response.status(), 200);
    return (await response.json()).data;
  }
  const login = await authenticate('login', {
    client: 'desktop',
    username,
    password: newPassword,
  });
  assert.equal(login.step, 'setup');
  const setup = await authenticate('totp/setup', { challengeToken: login.challengeToken });
  const { accessToken } = await authenticate('totp/activate', {
    challengeToken: setup.challengeToken,
    code: otp(setup.secret),
  });
  const result = await run({ username, groupName, headers: { Authorization: 'Bearer ' + accessToken } });

  await page.goto('/user-groups');
  await button('成员', group).click();
  await button('移除', member).click();
  await submit('确认移除');
  await member.waitFor({ state: 'detached' });
  await drawer.locator('.ant-drawer-close').click();
  await button('删除', group).click();
  await submit('确认删除');
  await group.waitFor({ state: 'detached' });

  await page.goto('/users');
  await button('删除', user).click();
  await submit('确认删除');
  await user.waitFor({ state: 'detached' });
  console.log('OK Users, password and TOTP resets, user groups and memberships');
  return result;
}
