import assert from 'node:assert/strict';
import { randomBytes } from 'node:crypto';
import { withServer, otp } from './fixture.mjs';
import { testTabs } from './tabs.mjs';
import { withTestUser } from './users.mjs';
import { testDevices } from './devices.mjs';
import { testRecords } from './records.mjs';
import { testRoles } from './roles.mjs';

await withServer(async ({ page, password, context, dir }) => {
  const button = (name) => page.getByRole('button', { name, exact: true });
  const heading = (name) => page.getByRole('heading', { level: 1, name, exact: true }).waitFor();
  const login = async (username) => {
    await page.getByLabel('用户名', { exact: true }).fill(username);
    await page.getByLabel('密码', { exact: true }).fill(password);
    await button('登录').click();
  };
  const response = await page.goto('/');
  assert.equal(response.status(), 200, '根路径应该返回内嵌后台');
  await login('admin');
  await heading('绑定身份验证器');
  const secret = (await page.locator('code').innerText()).replaceAll(' ', '');
  await page.getByLabel('动态验证码').fill(otp(secret));
  await button('确认绑定').click();
  await heading('概览');
  await page.getByText('暂无操作日志').waitFor();
  assert.ok(
    (await context.cookies()).some(
      (c) => c.name === 'desk_refresh' && c.httpOnly && c.secure && c.sameSite === 'Strict',
    ),
  );
  const oldCookie = (await context.cookies()).find((c) => c.name === 'desk_refresh').value;
  await page.reload();
  await heading('概览');
  await page.getByText('暂无操作日志').waitFor();
  assert.ok((await context.cookies()).some((c) => c.name === 'desk_refresh' && c.value !== oldCookie));
  await button('退出登录').click();
  await login('admin');
  await heading('两步验证');
  await page.getByLabel('动态验证码').fill(otp(secret, 1));
  await button('验证并登录').click();
  await heading('概览');
  await page.getByText('暂无操作日志').waitFor();
  console.log('OK Login, TOTP setup, cookie rotation, logout and TOTP sign-in');

  const enroll = async (hostname = 'Lab-Mac', token, os = 'macOS') => {
    const res = await context.request.post('/api/device/enroll', {
      data: {
        hostname,
        token,
        os,
        publicKey: randomBytes(32).toString('hex'),
      },
    });
    assert.equal(res.status(), 200);
    return (await res.json()).data;
  };
  const pending = await enroll();
  assert.equal(pending.state, 'pending');
  await page.goto('/overview');
  await page.locator('.metric.orange b').getByText('1', { exact: true }).waitFor();
  await page.getByRole('link', { name: /待审批设备/ }).click();
  await page.getByText('Lab-Mac', { exact: true }).waitFor();
  assert.equal(new URL(page.url()).searchParams.get('pending'), '1');
  const policies = await withTestUser(page, password, (member) =>
    testDevices(page, member, pending.deviceId, enroll),
  );
  await testRecords(page, dir, policies);
  await enroll();
  await testRoles(page, password, login, dir);
  await testTabs(page, password);
});
