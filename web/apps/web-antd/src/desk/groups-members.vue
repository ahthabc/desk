<script setup lang="ts">
import { computed, onMounted, ref, shallowRef } from 'vue';
import { Alert, Button, Drawer, InputSearch, Modal, Select, Table, message } from 'ant-design-vue';
import { RefreshCw } from 'lucide-vue-next';

import { allItems, api, me } from './api';
import { canChangeMember, canManage, eligibleMembers, roleLabels, type Member } from './users-access';

const { kind, group } = defineProps<{
  kind: 'user' | 'device';
  group: { id: string; name: string };
}>();
defineEmits<{ close: [] }>();
const path = `/admin/${kind}-groups/${group.id}/members`;
const userGroup = kind === 'user';
const writable = computed(() => canManage(me.value?.role));
const members = shallowRef<Member[]>([]);
const inventory = shallowRef<Member[]>([]);
const loading = ref(false);
const saving = ref(false);
const error = ref('');
const formError = ref('');
const selected = ref<string>();
const keyword = ref('');
const pending = shallowRef<{ member: Member; method: 'PUT' | 'DELETE' }>();
const adding = computed(() => pending.value?.method === 'PUT');

function displayName(member: Member) {
  return 'username' in member ? member.username : member.name || member.hostname;
}

function description(member: Member) {
  return 'username' in member ? roleLabels[member.role] : member.hostname;
}

const columns = computed(() => [
  { key: 'member', title: userGroup ? '用户名' : '设备名称' },
  { key: 'info', title: userGroup ? '角色' : '主机名', width: 130 },
  ...(writable.value ? [{ key: 'action', title: '操作', width: 85 }] : []),
]);
const rows = computed(() => {
  const key = keyword.value.toLowerCase().trim();
  return members.value.filter((m) =>
    [displayName(m), description(m), m.id].some((part) => part.toLowerCase().includes(key)),
  );
});
const choices = computed(() => eligibleMembers(me.value?.role, inventory.value, members.value));
const options = computed(() =>
  choices.value.map((member) => ({
    value: member.id,
    label: [displayName(member), description(member), member.id].filter(Boolean).join(' · '),
  })),
);

async function refresh() {
  if (loading.value) return;
  loading.value = true;
  error.value = '';
  selected.value = undefined;
  inventory.value = [];
  try {
    // 排重需要所有页的成员。审计员只需加载成员，无需查询候选目录。
    members.value = await allItems<Member>(path);
    if (writable.value) {
      inventory.value = await allItems<Member>(userGroup ? '/admin/users' : '/admin/devices');
    }
  } catch (e) {
    error.value = (e as Error).message;
  } finally {
    loading.value = false;
  }
}

function confirm(method: 'PUT' | 'DELETE', member?: Member) {
  if (!member || saving.value || loading.value || !canChangeMember(me.value?.role, member)) return;
  formError.value = '';
  pending.value = { method, member };
}

async function submit() {
  if (!pending.value || saving.value) return;
  const { member, method } = pending.value;
  if (!canChangeMember(me.value?.role, member)) return;
  saving.value = true;
  formError.value = '';
  try {
    await api(`${path}/${member.id}`, method);
    message.success(adding.value ? '已添加成员' : '已移除成员');
    pending.value = undefined;
    await refresh();
  } catch (e) {
    formError.value = (e as Error).message;
  } finally {
    saving.value = false;
  }
}

onMounted(refresh);
</script>

<template>
  <Drawer
    open
    width="min(660px, 100vw)"
    :closable="!saving"
    :mask-closable="!saving"
    :keyboard="!saving && !pending"
    @close="$emit('close')"
  >
    <template #title
      ><span class="member-name">{{ group.name }} · 成员</span></template
    >
    <template #extra>
      <Button aria-label="刷新成员" title="刷新成员" :loading="loading" :disabled="saving" @click="refresh">
        <template #icon><RefreshCw :size="16" /></template>
      </Button>
    </template>
    <Alert v-if="error" show-icon type="error" :message="error" />
    <div v-if="writable" class="member-row">
      <label class="picker-label" for="desk-member">选择成员</label>
      <Select
        id="desk-member"
        v-model:value="selected"
        show-search
        allow-clear
        option-filter-prop="label"
        :options="options"
        :placeholder="userGroup ? '搜索并选择用户' : '搜索并选择设备'"
        :loading="loading"
        :disabled="loading || saving || !!error"
        style="min-width: 0; flex: 1"
        not-found-content="暂无匹配的可添加成员"
      />
      <Button
        type="primary"
        :disabled="!selected || loading || saving"
        @click="
          confirm(
            'PUT',
            choices.find((m) => m.id === selected),
          )
        "
        >添加成员</Button
      >
    </div>
    <p v-if="userGroup && me?.role === 'admin'" class="muted">管理员只能添加或移除普通用户。</p>
    <div class="member-row">
      <strong>已加入（{{ members.length }}）</strong>
      <InputSearch v-model:value="keyword" allow-clear placeholder="搜索组内成员" style="width: 55%" />
    </div>
    <Table
      :key="keyword"
      row-key="id"
      size="small"
      :columns="columns"
      :data-source="rows"
      :loading="loading"
      :scroll="{ x: 500 }"
      :pagination="{ defaultPageSize: 10, showSizeChanger: true }"
      :locale="{ emptyText: keyword ? '没有匹配的成员' : '暂无成员' }"
    >
      <template #bodyCell="{ column, record }">
        <template v-if="column.key === 'member'">
          <strong class="member-name">{{ displayName(record as Member) }}</strong>
          <div class="muted">
            <code>{{ record.id }}</code>
          </div>
        </template>
        <span v-else-if="column.key === 'info'" class="member-name">{{
          description(record as Member)
        }}</span>
        <template v-else-if="column.key === 'action'">
          <Button
            v-if="canChangeMember(me?.role, record as Member)"
            type="link"
            size="small"
            danger
            :disabled="saving || loading"
            @click="confirm('DELETE', record as Member)"
            >移除</Button
          >
          <span v-else class="muted">只读</span>
        </template>
      </template>
    </Table>

    <Modal
      v-if="pending"
      open
      :title="adding ? '添加成员' : '移除成员'"
      :ok-text="adding ? '确认添加' : '确认移除'"
      :ok-button-props="{ danger: !adding }"
      :confirm-loading="saving"
      :cancel-button-props="{ disabled: saving }"
      :closable="!saving"
      :keyboard="!saving"
      :mask-closable="false"
      cancel-text="取消"
      @ok="submit"
      @cancel="pending = undefined"
    >
      <p class="member-name">
        确认将「{{ displayName(pending.member) }}」{{ adding ? '加入' : '移出' }}「{{ group.name }}」吗？
      </p>
      <p class="muted">{{ userGroup ? '用户' : '设备' }} ID　{{ pending.member.id }}</p>
      <p>{{ adding ? '该组的授权策略会立即应用于新成员。' : '失去授权的远程会话将被断开。' }}</p>
      <Alert v-if="formError" show-icon type="error" :message="formError" />
    </Modal>
  </Drawer>
</template>

<style scoped>
.picker-label {
  position: absolute;
  clip-path: inset(50%);
}
.member-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  margin-bottom: 16px;
}
.member-name {
  overflow-wrap: anywhere;
}
code {
  font-size: 12px;
}
</style>
