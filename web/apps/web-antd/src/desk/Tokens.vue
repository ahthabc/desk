<script setup lang="ts">
import { computed, onUnmounted, ref, shallowRef, watch } from 'vue';
import {
  Alert,
  Button,
  DatePicker,
  Form,
  FormItem,
  InputNumber,
  InputSearch,
  message,
  Modal,
  Select,
  Table,
  Tag,
} from 'ant-design-vue';
import { Copy, Plus, RefreshCw } from 'lucide-vue-next';
import dayjs, { type Dayjs } from 'dayjs';

import { allItems, api, formatTime } from './api';
import { type EnrollmentToken, tokenPayload, tokenState } from './devices-admin';
import { useInventory } from './devices-list';
import type { User } from './users-access';

const path = '/admin/enrollment-tokens';
const states = {
  available: { label: '可使用', color: 'success' },
  expired: { label: '已过期', color: 'default' },
  exhausted: { label: '已用完', color: 'default' },
  revoked: { label: '已撤销', color: 'error' },
};

const tokens = shallowRef<EnrollmentToken[]>([]);
const groups = shallowRef(new Map<string, string>());
const creators = shallowRef(new Map<string, string>());
const groupOptions = computed(() => Array.from(groups.value, ([value, label]) => ({ value, label })));
const keyword = ref('');
const now = ref(Date.now());
const timer = window.setInterval(() => {
  now.value = Date.now();
}, 5000);
onUnmounted(() => window.clearInterval(timer));

const rows = computed(() => {
  const search = keyword.value.trim().toLowerCase();
  return tokens.value
    .map((token) => ({
      ...token,
      group: groups.value.get(token.groupId) || token.groupId || '未指定',
      creator: creators.value.get(token.createdBy) || token.createdBy,
      status: states[tokenState(token, now.value)],
    }))
    .filter((t) => [t.id, t.group, t.creator].some((s) => s.toLowerCase().includes(search)));
});

async function fetchTokens() {
  const [list, deviceGroups, users] = await Promise.all([
    allItems<EnrollmentToken>(path),
    allItems<{ id: string; name: string }>('/admin/device-groups'),
    allItems<User>('/admin/users'),
  ]);
  tokens.value = list;
  groups.value = new Map(deviceGroups.map((g) => [g.id, g.name]));
  creators.value = new Map(users.map((u) => [u.id, u.username]));
  now.value = Date.now();
}
const { editable, loading, error, formError, saving, busy, pagination, refresh, save } = useInventory(
  fetchTokens,
  () => rows.value.length,
);
watch(keyword, () => {
  pagination.current = 1;
});

const columns = computed(() => [
  { title: '令牌编号', key: 'id', width: 270 },
  { title: '默认设备组', dataIndex: 'group', width: 150 },
  { title: '使用次数', key: 'uses', width: 105 },
  { title: '过期时间', key: 'expires', width: 180 },
  { title: '创建人', dataIndex: 'creator', width: 130 },
  { title: '状态', key: 'state', width: 95 },
  ...(editable.value ? [{ title: '操作', key: 'actions', width: 90 }] : []),
]);

const creating = ref(false);
const groupId = ref<string>();
const maxUses = ref(1);
const expiry = shallowRef<Dayjs>();
const created = shallowRef<{ id: string; token: string }>();
const target = ref<string>();

function startCreate() {
  formError.value = '';
  maxUses.value = 1;
  expiry.value = dayjs().add(24, 'hour').startOf('minute');
  groupId.value = undefined;
  creating.value = true;
}

function create() {
  void save(async () => {
    const body = tokenPayload(
      {
        groupId: groupId.value,
        maxUses: maxUses.value,
        expiresAtMs: expiry.value?.valueOf() ?? 0,
      },
      Date.now(),
    );
    created.value = await api<{ id: string; token: string }>(path, 'POST', body);
    creating.value = false;
  }, '已创建入网令牌');
}

async function copyToken() {
  if (!created.value) return;
  try {
    await navigator.clipboard.writeText(created.value.token);
    message.success('令牌已复制');
  } catch {
    message.warning('无法访问剪贴板，请选中令牌手动复制');
  }
}

function revoke() {
  const id = target.value;
  if (!id) return;
  void save(async () => {
    await api(`${path}/${id}/revoke`, 'POST');
    target.value = undefined;
  }, '入网令牌已撤销');
}
</script>

<template>
  <section class="panel">
    <div class="toolbar">
      <InputSearch
        v-model:value="keyword"
        allow-clear
        placeholder="搜索令牌编号、设备组或创建人"
        style="width: 280px; max-width: 100%"
      />
      <span class="spacer" />
      <Button title="刷新" aria-label="刷新" :loading="loading" :disabled="saving" @click="refresh">
        <template #icon><RefreshCw :size="16" /></template>
      </Button>
      <Button v-if="editable" type="primary" :disabled="busy" @click="startCreate">
        <template #icon><Plus :size="16" /></template>创建令牌
      </Button>
    </div>
    <Alert v-if="error" type="error" show-icon :message="error" />
    <Table
      row-key="id"
      :columns="columns"
      :data-source="rows"
      :loading="loading"
      :pagination="pagination"
      :scroll="{ x: editable ? 1020 : 930 }"
      :locale="{ emptyText: keyword ? '没有匹配的入网令牌' : '暂无入网令牌' }"
    >
      <template #bodyCell="{ column, record }">
        <code v-if="column.key === 'id'" style="font-size: 12px">{{ record.id }}</code>
        <template v-else-if="column.key === 'uses'">{{ record.uses }} / {{ record.maxUses }}</template>
        <template v-else-if="column.key === 'expires'">{{ formatTime(record.expiresAtMs) }}</template>
        <Tag v-else-if="column.key === 'state'" :color="record.status.color">{{ record.status.label }}</Tag>
        <template v-else-if="column.key === 'actions'">
          <Button
            v-if="!record.revoked"
            danger
            type="link"
            size="small"
            :disabled="busy"
            @click="
              formError = '';
              target = record.id;
            "
            >撤销</Button
          >
          <span v-else class="muted">—</span>
        </template>
      </template>
    </Table>
  </section>

  <Modal
    v-if="creating && editable"
    open
    title="创建入网令牌"
    ok-text="创建"
    :confirm-loading="saving"
    :cancel-button-props="{ disabled: saving }"
    :closable="!saving"
    :keyboard="!saving"
    :mask-closable="false"
    @ok="create"
    @cancel="creating = false"
  >
    <Form layout="vertical" :disabled="saving" @finish="create">
      <FormItem
        label="默认设备组"
        html-for="token-group"
        extra="使用此令牌的设备将直接启用，指定设备组后会自动加入该组。"
      >
        <Select
          id="token-group"
          v-model:value="groupId"
          allow-clear
          show-search
          option-filter-prop="label"
          placeholder="不自动加入设备组"
          :options="groupOptions"
        />
      </FormItem>
      <FormItem label="可用次数" html-for="token-uses" required>
        <InputNumber id="token-uses" v-model:value="maxUses" :min="1" style="width: 100%" />
      </FormItem>
      <FormItem label="过期时间" html-for="token-expiry" required>
        <DatePicker
          id="token-expiry"
          v-model:value="expiry"
          :show-time="{ format: 'HH:mm' }"
          format="YYYY-MM-DD HH:mm"
          style="width: 100%"
        />
      </FormItem>
      <Alert v-if="formError" type="error" show-icon :message="formError" />
    </Form>
  </Modal>

  <Modal
    v-if="created && editable"
    open
    title="入网令牌已创建"
    :closable="false"
    :keyboard="false"
    :mask-closable="false"
  >
    <Alert type="warning" show-icon message="令牌只显示这一次，请在关闭前复制并妥善保存。" />
    <p class="muted" style="margin-top: 16px">令牌编号　{{ created.id }}</p>
    <code class="token">{{ created.token }}</code>
    <template #footer>
      <Button @click="copyToken"
        ><template #icon><Copy :size="16" /></template>复制令牌</Button
      >
      <Button type="primary" @click="created = undefined">已保存，关闭</Button>
    </template>
  </Modal>

  <Modal
    v-if="target && editable"
    open
    title="撤销入网令牌"
    ok-text="确认撤销"
    :confirm-loading="saving"
    :ok-button-props="{ danger: true }"
    :cancel-button-props="{ disabled: saving }"
    :closable="!saving"
    :keyboard="!saving"
    :mask-closable="false"
    @ok="revoke"
    @cancel="target = undefined"
  >
    <p>
      令牌编号　<code>{{ target }}</code>
    </p>
    <p>撤销后此令牌将永久失效，已入网设备不受影响。</p>
    <Alert v-if="formError" type="error" show-icon :message="formError" />
  </Modal>
</template>

<style scoped>
.token {
  display: block;
  overflow-wrap: anywhere;
  user-select: all;
  padding: 14px;
  background: #f5f7fa;
  border-radius: 8px;
}
</style>
