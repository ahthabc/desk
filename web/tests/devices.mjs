import assert from 'node:assert/strict';

export async function testDevices(page) {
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

  await page.goto('/devices?pending=1');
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
  await button('撤销', token).click();
  await submit('确认撤销');
  await token.getByText('已撤销').waitFor();

  await page.goto('/policies');
  await button('新建策略').click();
  await dialog.getByLabel('策略名称').fill('实验室访问');
  await select(dialog.locator('#subject'), 'admin');
  await dialog.getByText('设备组', { exact: true }).click();
  await select(dialog.locator('#target'), 'Lab Group');
  await submit('创建');
  const policy = row('实验室访问');
  await policy.getByText('仅查看').waitFor();
  await button('编辑', policy).click();
  await dialog.getByText('设备', { exact: true }).click();
  await button('保存', dialog).click();
  await dialog.getByText('请选择授权主体和目标').waitFor();
  await select(dialog.locator('#target'), 'Lab-Desk');
  await dialog.getByText('完全控制', { exact: true }).click();
  await submit('保存');
  await policy.getByText('完全控制').waitFor();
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

  await page.goto('/device-groups');
  await button('成员', group).click();
  await button('移除', member).click();
  await submit('确认移除');
  await member.waitFor({ state: 'detached' });
  await drawer.locator('.ant-drawer-close').click();
  await button('删除', group).click();
  await submit('确认删除');
  await group.waitFor({ state: 'detached' });
  await page.goto('/devices');
  await button('删除', device).click();
  await submit('删除');
  await device.waitFor({ state: 'detached' });
  console.log('OK Device lifecycle, group membership, enrollment token and policy changes');
}
