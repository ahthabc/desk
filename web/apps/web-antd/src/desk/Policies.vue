<script setup lang="ts">
import { computed, ref, shallowRef, watch } from 'vue';
import {
  Alert,
  Button,
  Descriptions,
  DescriptionsItem,
  Form,
  FormItem,
  FormItemRest,
  Input,
  InputSearch,
  message,
  Modal,
  RadioButton,
  RadioGroup,
  Select,
  Table,
  Tag,
} from 'ant-design-vue';
import { Plus, RefreshCw } from 'lucide-vue-next';

import { allItems, api } from './api';
import { type Device, deviceLabel, type PolicyDraft, policyPayload } from './devices-admin';
import { useInventory } from './devices-list';
import type { User } from './users-access';

interface Policy extends Required<PolicyDraft> {
  id: string;
  createdBy: string;
}
interface Group {
  id: string;
  name: string;
}
const path = '/admin/policies';
const types = { user: '用户', user_group: '用户组', device: '设备', device_group: '设备组' };
const levels = { view: '仅查看', control: '完全控制' };
const policies = shallowRef<Policy[]>([]);
const names = shallowRef<Record<keyof typeof types, Map<string, string>>>({
  user: new Map(),
  user_group: new Map(),
  device: new Map(),
  device_group: new Map(),
});
async function fetchPolicies() {
  const [list, users, userGroups, devices, deviceGroups] = await Promise.all([
    allItems<Policy>(path),
    allItems<User>('/admin/users'),
    allItems<Group>('/admin/user-groups'),
    allItems<Device>('/admin/devices'),
    allItems<Group>('/admin/device-groups'),
  ]);
  policies.value = list;
  names.value = {
    user: new Map(users.map((u) => [u.id, u.username + (u.disabled ? '（已禁用）' : '')])),
    user_group: new Map(userGroups.map((g) => [g.id, g.name])),
    device: new Map(devices.map((d) => [d.id, deviceLabel(d)])),
    device_group: new Map(deviceGroups.map((g) => [g.id, g.name])),
  };
}

const keyword = ref('');
const rows = computed(() => {
  const search = keyword.value.trim().toLowerCase();
  return policies.value
    .map((p) => ({
      ...p,
      subject: names.value[p.subjectType].get(p.subjectId) || p.subjectId,
      target: names.value[p.targetType].get(p.targetId) || p.targetId,
      creator: names.value.user.get(p.createdBy) || p.createdBy,
    }))
    .filter((p) =>
      [p.name, p.subject, p.target, p.id, p.subjectId, p.targetId].some((s) =>
        s.toLowerCase().includes(search),
      ),
    );
});

const { editable, loading, error, formError, saving, busy, pagination, refresh, save } = useInventory(
  fetchPolicies,
  () => rows.value.length,
);
watch(keyword, () => {
  pagination.current = 1;
});
const columns = computed(() => [
  { title: '策略名称', key: 'name', width: 160 },
  { title: '授权主体', key: 'subject', width: 170 },
  { title: '授权目标', key: 'target', width: 210 },
  { title: '权限', key: 'permission', width: 110 },
  { title: '创建人', dataIndex: 'creator', width: 130 },
  { title: '操作', key: 'actions', width: editable.value ? 175 : 85 },
]);

const mode = ref<'create' | 'delete' | 'detail' | 'edit'>();
const selected = ref<Policy>();
function emptyPolicy(): PolicyDraft {
  return { name: '', subjectType: 'user', targetType: 'device', permission: 'view' };
}
const draft = ref<PolicyDraft>(emptyPolicy());
function options(type: keyof typeof types) {
  return Array.from(names.value[type], ([value, label]) => ({ value, label }));
}
const subjects = computed(() => options(draft.value.subjectType));
const targets = computed(() => options(draft.value.targetType));

function newPolicy() {
  formError.value = '';
  selected.value = undefined;
  draft.value = emptyPolicy();
  mode.value = 'create';
}

async function openPolicy(id: string, next: 'delete' | 'detail' | 'edit') {
  if (busy.value) return;
  loading.value = true;
  formError.value = '';
  try {
    selected.value = await api<Policy>(`${path}/${id}`);
    draft.value = { ...selected.value };
    mode.value = next;
  } catch (err) {
    message.error((err as Error).message);
  } finally {
    loading.value = false;
  }
}

function submit() {
  const action = mode.value;
  if (!action || action === 'detail') return;
  const item = selected.value;
  const success = { edit: '策略已更新', create: '策略已创建', delete: '策略已删除' };
  void save(async () => {
    if (action === 'create') {
      await api(path, 'POST', policyPayload(draft.value));
    } else if (item) {
      const url = `${path}/${item.id}`;
      if (action === 'edit') await api(url, 'PUT', policyPayload(draft.value));
      else await api(url, 'DELETE');
    }
    mode.value = undefined;
  }, success[action]);
}
</script>

<template>
  <section class="panel">
    <div class="toolbar">
      <InputSearch
        v-model:value="keyword"
        allow-clear
        placeholder="搜索策略名称、主体或目标"
        style="width: 280px; max-width: 100%"
      />
      <span class="spacer" />
      <Button title="刷新" aria-label="刷新" :loading="loading" :disabled="saving" @click="refresh">
        <template #icon><RefreshCw :size="16" /></template>
      </Button>
      <Button v-if="editable" type="primary" :disabled="busy" @click="newPolicy">
        <template #icon><Plus :size="16" /></template>新建策略
      </Button>
    </div>
    <Alert v-if="error" type="error" show-icon :message="error" />
    <Table
      row-key="id"
      :columns="columns"
      :data-source="rows"
      :loading="loading"
      :pagination="pagination"
      :scroll="{ x: editable ? 955 : 865 }"
      :locale="{ emptyText: keyword ? '没有匹配的授权策略' : '暂无授权策略' }"
    >
      <template #bodyCell="{ column, record }">
        <strong v-if="column.key === 'name'">{{ record.name }}</strong>
        <template v-else-if="column.key === 'subject'">
          <div>{{ record.subject }}</div>
          <span class="muted">{{ types[record.subjectType as Policy['subjectType']] }}</span>
        </template>
        <template v-else-if="column.key === 'target'">
          <div>{{ record.target }}</div>
          <span class="muted">{{ types[record.targetType as Policy['targetType']] }}</span>
        </template>
        <Tag
          v-else-if="column.key === 'permission'"
          :color="record.permission === 'view' ? 'blue' : 'purple'"
        >
          {{ levels[record.permission as Policy['permission']] }}
        </Tag>
        <template v-else-if="column.key === 'actions'">
          <Button type="link" size="small" :disabled="busy" @click="openPolicy(record.id, 'detail')"
            >详情</Button
          >
          <template v-if="editable">
            <Button type="link" size="small" :disabled="busy" @click="openPolicy(record.id, 'edit')"
              >编辑</Button
            >
            <Button
              type="link"
              size="small"
              danger
              :disabled="busy"
              @click="openPolicy(record.id, 'delete')"
              >删除</Button
            >
          </template>
        </template>
      </template>
    </Table>
  </section>

  <Modal
    v-if="mode === 'detail' && selected"
    open
    title="策略详情"
    :footer="null"
    @cancel="mode = undefined"
  >
    <Descriptions
      bordered
      :column="1"
      size="small"
      :label-style="{ width: '108px' }"
      :content-style="{ overflowWrap: 'anywhere' }"
    >
      <DescriptionsItem label="策略名称">{{ selected.name }}</DescriptionsItem>
      <DescriptionsItem label="策略编号">{{ selected.id }}</DescriptionsItem>
      <DescriptionsItem :label="types[selected.subjectType]">
        {{ names[selected.subjectType].get(selected.subjectId) }}
        <div class="muted">{{ selected.subjectId }}</div>
      </DescriptionsItem>
      <DescriptionsItem :label="types[selected.targetType]">
        {{ names[selected.targetType].get(selected.targetId) }}
        <div class="muted">{{ selected.targetId }}</div>
      </DescriptionsItem>
      <DescriptionsItem label="权限">{{ levels[selected.permission] }}</DescriptionsItem>
      <DescriptionsItem label="创建人">{{
        names.user.get(selected.createdBy) || selected.createdBy
      }}</DescriptionsItem>
    </Descriptions>
  </Modal>

  <Modal
    v-if="editable && mode && mode !== 'detail'"
    open
    :title="mode === 'delete' ? '删除策略' : mode === 'create' ? '新建策略' : '编辑策略'"
    :ok-text="mode === 'delete' ? '确认删除' : mode === 'create' ? '创建' : '保存'"
    :confirm-loading="saving"
    :ok-button-props="{ danger: mode === 'delete' }"
    :cancel-button-props="{ disabled: saving }"
    :closable="!saving"
    :keyboard="!saving"
    :mask-closable="false"
    @ok="submit"
    @cancel="mode = undefined"
  >
    <template v-if="mode === 'delete' && selected">
      <p>确认删除策略「{{ selected.name }}」？</p>
      <p>
        {{ types[selected.subjectType] }}「{{
          names[selected.subjectType].get(selected.subjectId) || selected.subjectId
        }}」 对{{ types[selected.targetType] }}「{{
          names[selected.targetType].get(selected.targetId) || selected.targetId
        }}」 的{{ levels[selected.permission] }}授权将被移除。
      </p>
      <Alert type="warning" show-icon message="删除后权限不足的会话将断开。" />
    </template>
    <Form v-else layout="vertical" :disabled="saving" @finish="submit">
      <FormItem label="策略名称" required html-for="policy-name">
        <Input id="policy-name" v-model:value="draft.name" placeholder="输入策略名称" />
      </FormItem>
      <FormItem label="授权主体" required html-for="subject">
        <div class="choice">
          <FormItemRest>
            <RadioGroup v-model:value="draft.subjectType" @change="draft.subjectId = undefined">
              <RadioButton value="user">用户</RadioButton>
              <RadioButton value="user_group">用户组</RadioButton>
            </RadioGroup>
          </FormItemRest>
          <Select
            id="subject"
            v-model:value="draft.subjectId"
            show-search
            option-filter-prop="label"
            :placeholder="'选择' + types[draft.subjectType]"
            :options="subjects"
          />
        </div>
      </FormItem>
      <FormItem label="授权目标" required html-for="target">
        <div class="choice">
          <FormItemRest>
            <RadioGroup v-model:value="draft.targetType" @change="draft.targetId = undefined">
              <RadioButton value="device">设备</RadioButton>
              <RadioButton value="device_group">设备组</RadioButton>
            </RadioGroup>
          </FormItemRest>
          <Select
            id="target"
            v-model:value="draft.targetId"
            show-search
            option-filter-prop="label"
            :placeholder="'选择' + types[draft.targetType]"
            :options="targets"
          />
        </div>
      </FormItem>
      <FormItem label="权限" required extra="完全控制包含查看。多条策略同时匹配时，按最高权限生效。">
        <RadioGroup v-model:value="draft.permission">
          <RadioButton value="view">仅查看</RadioButton>
          <RadioButton value="control">完全控制</RadioButton>
        </RadioGroup>
      </FormItem>
      <Alert v-if="mode === 'edit'" type="warning" show-icon message="保存后权限不足的会话将断开。" />
    </Form>
    <Alert v-if="formError" type="error" show-icon :message="formError" />
  </Modal>
</template>

<style scoped>
.choice {
  display: flex;
  gap: 12px;
  flex-wrap: wrap;
}
.choice .ant-select {
  min-width: 0;
  flex: 1 1 180px;
}
</style>
