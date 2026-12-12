<script setup lang="ts">
import { computed, ref } from 'vue';
import {
  Alert,
  Button,
  Form,
  FormItem,
  Input,
  InputSearch,
  Modal,
  Space,
  Table,
  message,
} from 'ant-design-vue';
import { Plus, RefreshCw } from 'lucide-vue-next';

import { api, me } from './api';
import GroupsMembers from './groups-members.vue';
import { canManage, groupName } from './users-access';
import { useDirectory } from './users-directory';

interface Group {
  id: string;
  name: string;
}

const props = defineProps<{ kind: 'device' | 'user' }>();
const path = `/admin/${props.kind}-groups`;
const label = props.kind === 'user' ? '用户组' : '设备组';
const { data, error, loading, pagination, query, refresh, search } = useDirectory<Group>(
  path,
  (group) => group.name,
);
const writable = computed(() => canManage(me.value?.role));
const columns = [
  { key: 'name', title: `${label}名称` },
  { key: 'id', title: '组 ID', width: 310 },
  { key: 'actions', title: '操作', width: 210 },
];

const membersOf = ref<Group>();
const action = ref<'create' | 'edit' | 'delete'>();
const target = ref<Group>();
const name = ref('');
const saving = ref(false);
const formError = ref('');
const titles = { create: '新建', edit: '编辑', delete: '删除' };
const confirm = { create: '创建', edit: '保存', delete: '确认删除' };

function open(kind: 'create' | 'edit' | 'delete', group?: Group) {
  target.value = group;
  action.value = kind;
  name.value = group?.name ?? '';
  formError.value = '';
}

async function submit() {
  if (!action.value || saving.value || !writable.value) return;
  saving.value = true;
  formError.value = '';
  try {
    if (action.value === 'create') {
      await api(path, 'POST', { name: groupName(name.value) });
    } else if (target.value) {
      const item = `${path}/${target.value.id}`;
      if (action.value === 'edit') {
        const next = groupName(name.value);
        if (next === target.value.name) throw new Error('请先修改组名');
        await api(item, 'PATCH', { name: next });
      } else {
        await api(item, 'DELETE');
      }
    }
    message.success(`${titles[action.value]}${label}成功`);
    action.value = undefined;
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
        placeholder="搜索组名或组 ID"
        style="width: 260px; max-width: 100%"
        @search="search"
      />
      <span class="spacer" />
      <Button title="刷新" aria-label="刷新" :loading="loading" @click="refresh()">
        <template #icon><RefreshCw :size="16" /></template>
      </Button>
      <Button v-if="writable" type="primary" @click="open('create')">
        <template #icon><Plus :size="16" /></template>
        新建{{ label }}
      </Button>
    </div>

    <Alert v-if="error" type="error" show-icon :message="error" />
    <Table
      row-key="id"
      :loading="loading"
      :data-source="data.items"
      :columns="columns"
      :pagination="pagination"
      :scroll="{ x: 730 }"
      :locale="{ emptyText: query ? '没有匹配的组' : '暂无' + label }"
    >
      <template #bodyCell="{ column, record }">
        <strong v-if="column.key === 'name'">{{ record.name }}</strong>
        <code v-else-if="column.key === 'id'" class="muted">{{ record.id }}</code>
        <Space v-else-if="column.key === 'actions'" :size="0">
          <Button type="link" size="small" @click="membersOf = record as Group">成员</Button>
          <template v-if="writable">
            <Button type="link" size="small" @click="open('edit', record as Group)">编辑</Button>
            <Button type="link" size="small" danger @click="open('delete', record as Group)">删除</Button>
          </template>
        </Space>
      </template>
    </Table>

    <GroupsMembers v-if="membersOf" :kind="kind" :group="membersOf" @close="membersOf = undefined" />

    <Modal
      v-if="action"
      open
      :title="titles[action] + label"
      :ok-text="confirm[action]"
      :ok-button-props="{ danger: action === 'delete' }"
      :confirm-loading="saving"
      :cancel-button-props="{ disabled: saving }"
      :closable="!saving"
      :keyboard="!saving"
      :mask-closable="false"
      cancel-text="取消"
      @ok="submit"
      @cancel="action = undefined"
    >
      <template v-if="action === 'delete'">
        <p>
          确定永久删除{{ label }}「<strong>{{ target?.name }}</strong
          >」吗？
        </p>
        <p>
          请先移除所有成员和引用该组的授权策略{{ kind === 'device' ? '，并撤销关联的有效入网令牌' : '' }}。
        </p>
      </template>
      <Form v-else layout="vertical" :disabled="saving" @finish="submit">
        <FormItem label="组名" html-for="desk-group-name" required extra="1–128 个字符">
          <Input id="desk-group-name" v-model:value="name" />
        </FormItem>
      </Form>
      <Alert v-if="formError" type="error" show-icon :message="formError" />
    </Modal>
  </section>
</template>

<style scoped>
code {
  font-size: 12px;
}
strong {
  overflow-wrap: anywhere;
}
</style>
