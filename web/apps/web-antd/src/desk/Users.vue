<script setup lang="ts">
import { computed, reactive, ref } from 'vue';
import {
  Alert,
  Button,
  Form,
  FormItem,
  Input,
  InputPassword,
  InputSearch,
  Modal,
  Select,
  Space,
  Table,
  Tag,
  message,
} from 'ant-design-vue';
import { Plus, RefreshCw } from 'lucide-vue-next';

import { api, me } from './api';
import {
  canManage,
  canManageUser,
  roleLabels,
  userRequest,
  type Role,
  type User,
  type UserAction,
} from './users-access';
import { useDirectory } from './users-directory';

const { data, error, loading, pagination, query, refresh, search } = useDirectory<User>(
  '/admin/users',
  (u) => u.username,
);
const writable = computed(() => canManage(me.value?.role));
const roles = computed(() =>
  (Object.keys(roleLabels) as Role[])
    .filter((role) => canManageUser(me.value?.role, role))
    .map((value) => ({ value, label: roleLabels[value] })),
);
const columns = computed(() => [
  { key: 'username', title: '用户名' },
  { key: 'role', title: '角色', width: 135 },
  { key: 'disabled', title: '状态', width: 110 },
  ...(writable.value ? [{ key: 'actions', title: '操作', width: 375 }] : []),
]);

const actions = {
  create: { title: '新建用户', ok: '创建', hint: '' },
  edit: { title: '编辑用户', ok: '保存', hint: '保存后，该账号需要重新登录。' },
  password: { title: '重置密码', ok: '确认重置', hint: '原密码将失效，该账号需要使用新密码重新登录。' },
  totp: {
    title: '重置 TOTP',
    ok: '确认重置',
    hint: '原验证器将失效。如果系统要求两步验证，该用户下次登录时需要重新绑定。',
  },
  enable: { title: '启用用户', ok: '确认启用', hint: '该用户将可以重新登录，并按现有授权策略访问设备。' },
  disable: { title: '禁用用户', ok: '确认禁用', hint: '该用户将无法登录，正在进行的远程会话也会断开。' },
  delete: {
    title: '删除用户',
    ok: '确认删除',
    hint: '将永久删除账号并移除所有组成员关系。请先移除该用户的直接授权策略。',
  },
};
const action = ref<UserAction>();
const target = ref<User>();
const form = reactive({ username: '', role: 'user' as Role, password: '' });
const saving = ref(false);
const formError = ref('');
const isSelf = computed(() => !!target.value && target.value.id === me.value?.id);

function open(kind: UserAction, user?: User) {
  target.value = user;
  action.value = kind;
  form.username = user?.username ?? '';
  form.role = user?.role ?? 'user';
  form.password = '';
  formError.value = '';
}

function close() {
  action.value = undefined;
  form.password = '';
}

async function submit() {
  if (saving.value || !action.value) return;
  saving.value = true;
  formError.value = '';
  try {
    const { path, method, body } = userRequest(me.value?.role, action.value, target.value, form);
    await api(path, method, body);
    message.success(`${actions[action.value].title}成功`);
    close();
    if (isSelf.value) {
      window.location.reload();
      return;
    }
    await refresh();
  } catch (e) {
    formError.value = (e as Error).message;
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <section class="panel">
    <div class="toolbar">
      <InputSearch
        allow-clear
        placeholder="搜索用户名或用户 ID"
        style="width: 260px; max-width: 100%"
        @search="search"
      />
      <span class="spacer" />
      <Button title="刷新" aria-label="刷新" :loading="loading" @click="refresh()">
        <template #icon><RefreshCw :size="16" /></template>
      </Button>
      <Button v-if="writable" type="primary" @click="open('create')">
        <template #icon><Plus :size="16" /></template>
        新建用户
      </Button>
    </div>
    <Alert v-if="error" type="error" show-icon :message="error" />
    <Table
      row-key="id"
      :loading="loading"
      :columns="columns"
      :data-source="data.items"
      :pagination="pagination"
      :scroll="{ x: writable ? 910 : 540 }"
      :locale="{ emptyText: query ? '没有匹配的用户' : '暂无用户' }"
    >
      <template #bodyCell="{ column, record }">
        <template v-if="column.key === 'username'">
          <strong>{{ record.username }}</strong>
          <Tag v-if="record.id === me?.id" color="blue" style="margin-left: 8px">当前账号</Tag>
          <div class="muted user-id">{{ record.id }}</div>
        </template>
        <template v-else-if="column.key === 'role'">{{ roleLabels[record.role as Role] }}</template>
        <Tag v-else-if="column.key === 'disabled'" :color="record.disabled ? 'error' : 'success'">
          {{ record.disabled ? '已禁用' : '已启用' }}
        </Tag>
        <template v-else-if="column.key === 'actions'">
          <Space v-if="canManageUser(me?.role, record.role)" :size="0">
            <Button type="link" size="small" @click="open('edit', record as User)">编辑</Button>
            <Button
              type="link"
              size="small"
              @click="open(record.disabled ? 'enable' : 'disable', record as User)"
            >
              {{ record.disabled ? '启用' : '禁用' }}
            </Button>
            <Button type="link" size="small" @click="open('password', record as User)">重置密码</Button>
            <Button type="link" size="small" @click="open('totp', record as User)">重置 TOTP</Button>
            <Button type="link" size="small" danger @click="open('delete', record as User)">删除</Button>
          </Space>
          <span v-else class="muted">仅超级管理员可管理</span>
        </template>
      </template>
    </Table>

    <Modal
      v-if="action"
      open
      :title="actions[action].title"
      :ok-text="actions[action].ok"
      :ok-button-props="{ danger: ['disable', 'delete', 'totp'].includes(action) }"
      :confirm-loading="saving"
      :cancel-button-props="{ disabled: saving }"
      :closable="!saving"
      :keyboard="!saving"
      :mask-closable="false"
      cancel-text="取消"
      @ok="submit"
      @cancel="close"
    >
      <p v-if="target">
        账号 <strong>{{ target.username }}</strong>
      </p>
      <p v-if="actions[action].hint">{{ actions[action].hint }}</p>
      <Alert
        v-if="isSelf"
        type="warning"
        show-icon
        message="你正在修改当前登录的账号，确认后将退出后台。"
      />
      <Form layout="vertical" :disabled="saving" @finish="submit">
        <template v-if="action === 'create' || action === 'edit'">
          <FormItem
            label="用户名"
            required
            html-for="desk-username"
            extra="3–64 位，支持英文字母、数字、下划线、点和短横线，字母会转为小写。"
          >
            <Input id="desk-username" v-model:value="form.username" autocomplete="off" />
          </FormItem>
          <FormItem v-if="roles.length > 1" label="角色" html-for="desk-role" required>
            <Select id="desk-role" v-model:value="form.role" :options="roles" />
          </FormItem>
          <FormItem v-else label="角色">普通用户</FormItem>
        </template>
        <FormItem
          v-if="action === 'create' || action === 'password'"
          :label="action === 'create' ? '初始密码' : '新密码'"
          required
          html-for="desk-password"
          extra="12–128 字节，按 UTF-8 编码计算。"
        >
          <InputPassword id="desk-password" v-model:value="form.password" autocomplete="new-password" />
        </FormItem>
        <Alert v-if="formError" type="error" show-icon :message="formError" />
      </Form>
    </Modal>
  </section>
</template>

<style scoped>
.user-id {
  font-family: ui-monospace, monospace;
  font-size: 12px;
  margin-top: 3px;
}
strong {
  overflow-wrap: anywhere;
}
</style>
