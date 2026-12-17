<script setup lang="ts">
import { computed, onMounted, reactive, ref, shallowRef, watch } from 'vue';
import {
  Alert,
  AutoComplete,
  Button,
  Descriptions,
  DescriptionsItem,
  Modal,
  RangePicker,
  Select,
  Table,
  Tag,
  message,
} from 'ant-design-vue';
import dayjs, { type Dayjs } from 'dayjs';
import { RefreshCw, Search } from 'lucide-vue-next';

import { allItems, api, formatTime, me, type Page } from './api';
import { canManage, type User } from './users-access';
import type { Device } from './devices-admin';
import {
  actionLabel,
  actionOptions,
  canTerminate,
  factLabel,
  identityId,
  identityOptions,
  reasonLabel,
  recordsPath,
  snapshot,
  stateLabel,
  type AuditLog,
  type RecordFilters,
  type RecordKind,
  type Session,
  type SessionFact,
} from './records-model';

const props = defineProps<{ kind: RecordKind }>();
const sessions = computed(() => props.kind === 'sessions');
const writable = computed(() => canManage(me.value?.role));
type Row = Session | AuditLog;

const columns = computed(() =>
  sessions.value
    ? [
        { key: 'issued', title: '签发时间', width: 180 },
        { key: 'user', title: '发起人' },
        { key: 'device', title: '目标设备' },
        { key: 'permission', title: '权限', width: 84 },
        { key: 'path', title: '连接方式', width: 100 },
        { key: 'state', title: '状态', width: 118 },
        { key: 'actions', title: '操作', width: writable.value ? 175 : 88 },
      ]
    : [
        { key: 'at', title: '操作时间', width: 180 },
        { key: 'actor', title: '操作人' },
        { key: 'action', title: '操作类型', width: 160 },
        { key: 'object', title: '操作对象' },
        { key: 'ip', title: '来源 IP', width: 150 },
        { key: 'actions', title: '操作', width: 88 },
      ],
);

const colors: Record<string, string> = {
  issued: 'blue',
  reserved: 'gold',
  established: 'success',
  ended: 'default',
  failed: 'error',
};
function pathLabel(path: string) {
  return path === 'direct' ? '直连' : path === 'relay' ? '中继' : path || '—';
}

const people = shallowRef<ReturnType<typeof identityOptions>>([]);
const devices = shallowRef<ReturnType<typeof identityOptions>>([]);
const names = computed(() => new Map(people.value.map(({ id, name }) => [id, name])));
const person = ref('');
const device = ref('');
const action = ref<string>();
const range = ref<[Dayjs, Dayjs]>();
const timeOptions = { defaultValue: [dayjs().startOf('day'), dayjs().endOf('day')] };
const items = shallowRef<Row[]>([]);
const loading = ref(false);
const error = ref('');
const pagination = reactive({
  current: 1,
  pageSize: 10,
  total: 0,
  showSizeChanger: true,
  showTotal: (n: number) => `共 ${n} 条`,
  onChange(page: number, size: number) {
    pagination.current = size === pagination.pageSize ? page : 1;
    pagination.pageSize = size;
    void refresh();
  },
});

// 目录仅供选择和补全姓名。即使目录不可用，也能检索历史记录。
async function loadDirectory() {
  try {
    const users = await allItems<User>('/admin/users');
    people.value = identityOptions(users.map(({ id, username }) => ({ id, name: username })));
    if (sessions.value) devices.value = identityOptions(await allItems<Device>('/admin/devices'));
  } catch {
    message.warning('部分名称无法加载，仍可输入完整 ID 查询');
  }
}

let applied: RecordFilters = {};
let sequence = 0;
async function refresh() {
  const request = ++sequence;
  loading.value = true;
  error.value = '';
  try {
    const path = recordsPath(props.kind, applied, pagination.current, pagination.pageSize);
    const result = await api<Page<Row>>(path);
    if (request !== sequence) return;
    items.value = result.items;
    pagination.total = result.total;
  } catch (err) {
    if (request !== sequence) return;
    error.value = (err as Error).message;
    items.value = [];
    pagination.total = 0;
  } finally {
    if (request === sequence) loading.value = false;
  }
}

function search() {
  try {
    applied = {
      personId: identityId(person.value, people.value),
      deviceId: identityId(device.value, devices.value),
      action: action.value,
      fromMs: range.value?.[0].startOf('second').valueOf(),
      toMs: range.value?.[1].endOf('second').valueOf(),
    };
  } catch (err) {
    message.warning((err as Error).message);
    return;
  }
  pagination.current = 1;
  void refresh();
}

function reset() {
  person.value = device.value = '';
  action.value = range.value = undefined;
  search();
}

onMounted(() => {
  void refresh();
  void loadDirectory();
});

const detail = shallowRef<Row>();
// 只有票据带安全桌面许可的会话才有这些事件，按被控端报告的次序显示。
const events = shallowRef<SessionFact[]>([]);
const eventsError = ref('');
let eventRequest = 0;
watch(detail, async (row) => {
  const request = ++eventRequest;
  events.value = [];
  eventsError.value = '';
  if (!row || !('state' in row) || !row.secureDesktop) return;
  try {
    const result = await api<SessionFact[]>(`/admin/sessions/${row.id}/events`);
    if (request === eventRequest) events.value = result;
  } catch (err) {
    if (request === eventRequest) eventsError.value = (err as Error).message;
  }
});
const selected = shallowRef<Session>();
const saving = ref(false);
async function terminate() {
  const row = selected.value;
  if (saving.value || !row || !canTerminate(me.value?.role, row.state)) return;
  saving.value = true;
  try {
    await api(`/admin/sessions/${row.id}/terminate`, 'POST');
    message.success('会话授权已撤销');
    selected.value = undefined;
    await refresh();
  } catch (err) {
    message.error((err as Error).message);
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <section class="panel">
    <form class="toolbar" @submit.prevent="search">
      <label class="visually-hidden" for="records-person">{{ sessions ? '发起人' : '操作人' }}</label>
      <AutoComplete
        id="records-person"
        v-model:value="person"
        class="lookup"
        allow-clear
        :options="people"
        :filter-option="true"
        option-filter-prop="value"
        :dropdown-match-select-width="310"
        :placeholder="sessions ? '用户名或用户 ID' : '操作人或用户 ID'"
      >
        <template #option="{ name, id }">
          {{ name }}
          <div class="muted identifier">{{ id }}</div>
        </template>
      </AutoComplete>
      <label class="visually-hidden" for="records-target">{{ sessions ? '目标设备' : '操作类型' }}</label>
      <AutoComplete
        v-if="sessions"
        id="records-target"
        v-model:value="device"
        class="lookup"
        allow-clear
        :options="devices"
        :filter-option="true"
        option-filter-prop="value"
        :dropdown-match-select-width="310"
        placeholder="设备名称或设备 ID"
      >
        <template #option="{ name, id }">
          {{ name }}
          <div class="muted identifier">{{ id }}</div>
        </template>
      </AutoComplete>
      <Select
        v-else
        id="records-target"
        v-model:value="action"
        class="lookup"
        allow-clear
        show-search
        :options="actionOptions"
        option-filter-prop="label"
        placeholder="全部操作类型"
      />
      <RangePicker
        v-model:value="range"
        class="dates"
        :show-time="timeOptions"
        format="YYYY-MM-DD HH:mm:ss"
        :placeholder="sessions ? ['签发开始时间', '签发结束时间'] : ['操作开始时间', '操作结束时间']"
      />
      <Button type="primary" html-type="submit" :loading="loading">
        <template #icon><Search :size="16" /></template>查询
      </Button>
      <Button @click="reset">重置</Button>
      <span class="spacer" />
      <Button title="刷新" aria-label="刷新" :loading="loading" @click="refresh">
        <template #icon><RefreshCw :size="16" /></template>
      </Button>
    </form>
    <Alert v-if="error" type="error" show-icon :message="error" />
    <Table
      row-key="id"
      :columns="columns"
      :data-source="items"
      :pagination="pagination"
      :loading="loading"
      :scroll="{ x: sessions ? 980 : 960 }"
      :locale="{ emptyText: sessions ? '暂无会话记录' : '暂无操作日志' }"
    >
      <template #bodyCell="{ column, record }">
        <template v-if="column.key === 'actions'">
          <Button type="link" size="small" @click="detail = record as Row">详情</Button>
          <Button
            v-if="'state' in record && canTerminate(me?.role, record.state)"
            type="link"
            size="small"
            danger
            :disabled="loading"
            @click="selected = record as Session"
            >强制断开</Button
          >
        </template>
        <template v-else-if="'state' in record">
          <template v-if="column.key === 'issued'">{{ formatTime(record.issuedAtMs) }}</template>
          <template v-else-if="column.key === 'user'">
            <strong>{{ record.username }}</strong>
            <div class="muted">{{ record.controllerIp }}</div>
          </template>
          <template v-else-if="column.key === 'device'">{{
            record.deviceName || record.deviceId
          }}</template>
          <template v-else-if="column.key === 'permission'">
            {{ record.permission === 'control' ? '控制' : '查看' }}
            <Tag v-if="record.secureDesktop" color="purple">安全桌面</Tag>
          </template>
          <template v-else-if="column.key === 'path'">{{ pathLabel(record.path) }}</template>
          <template v-else-if="column.key === 'state'">
            <Tag :color="colors[record.state]">{{ stateLabel(record.state) }}</Tag>
            <div v-if="record.reason" class="muted">{{ reasonLabel(record.reason) }}</div>
          </template>
        </template>
        <template v-else>
          <template v-if="column.key === 'at'">{{ formatTime(record.atMs) }}</template>
          <template v-else-if="column.key === 'actor'">
            <strong>{{ names.get(record.actorId) }}</strong>
            <div class="muted identifier">{{ record.actorId }}</div>
          </template>
          <template v-else-if="column.key === 'action'">{{ actionLabel(record.action) }}</template>
          <template v-else-if="column.key === 'object'">
            <span class="identifier">{{
              record.object === 'require_totp' ? '强制启用 TOTP' : record.object
            }}</span>
          </template>
          <template v-else-if="column.key === 'ip'">{{ record.ip }}</template>
        </template>
      </template>
    </Table>
  </section>

  <Modal
    v-if="detail"
    open
    :title="sessions ? '会话详情' : '操作日志详情'"
    :footer="null"
    :width="630"
    @cancel="detail = undefined"
  >
    <Descriptions
      size="small"
      bordered
      :column="1"
      :label-style="{ width: '124px' }"
      :content-style="{ overflowWrap: 'anywhere' }"
    >
      <template v-if="'state' in detail">
        <DescriptionsItem label="会话 ID"
          ><code>{{ detail.id }}</code></DescriptionsItem
        >
        <DescriptionsItem label="状态">
          <Tag :color="colors[detail.state]">{{ stateLabel(detail.state) }}</Tag>
        </DescriptionsItem>
        <DescriptionsItem label="发起人"
          >{{ detail.username }}
          <div class="muted identifier">{{ detail.userId }}</div></DescriptionsItem
        >
        <DescriptionsItem label="目标设备"
          >{{ detail.deviceName }}
          <div class="muted identifier">{{ detail.deviceId }}</div></DescriptionsItem
        >
        <DescriptionsItem label="权限">{{
          detail.permission === 'control' ? '控制' : '查看'
        }}</DescriptionsItem>
        <DescriptionsItem v-if="detail.secureDesktop" label="安全桌面">
          票据带许可，可进入 Windows 登录界面、锁屏和 UAC 提示
        </DescriptionsItem>
        <DescriptionsItem label="主控端 IP">{{ detail.controllerIp }}</DescriptionsItem>
        <DescriptionsItem label="连接方式">{{ pathLabel(detail.path) }}</DescriptionsItem>
        <DescriptionsItem v-if="detail.relayAddr" label="分配的中继">{{
          detail.relayAddr
        }}</DescriptionsItem>
        <DescriptionsItem v-if="detail.reconnectOf" label="原会话 ID">{{
          detail.reconnectOf
        }}</DescriptionsItem>
        <DescriptionsItem label="签发时间">{{ formatTime(detail.issuedAtMs) }}</DescriptionsItem>
        <DescriptionsItem label="预留时间">{{ formatTime(detail.reservedAtMs) }}</DescriptionsItem>
        <DescriptionsItem label="开始时间">{{ formatTime(detail.startedAtMs) }}</DescriptionsItem>
        <DescriptionsItem label="授权撤销时间">{{ formatTime(detail.revokedAtMs) }}</DescriptionsItem>
        <DescriptionsItem label="结束时间">
          {{ formatTime(detail.endedAtMs) }}
          <Tag v-if="detail.endEstimated" color="warning">估计值</Tag>
          <span v-else-if="detail.revokedAtMs && !detail.endedAtMs" class="muted">尚未上报</span>
        </DescriptionsItem>
        <DescriptionsItem label="结束原因">
          {{ reasonLabel(detail.reason) || '—' }}
          <code v-if="detail.reason" class="muted">{{ detail.reason }}</code>
        </DescriptionsItem>
      </template>
      <template v-else>
        <DescriptionsItem label="日志 ID"
          ><code>{{ detail.id }}</code></DescriptionsItem
        >
        <DescriptionsItem label="操作时间">{{ formatTime(detail.atMs) }}</DescriptionsItem>
        <DescriptionsItem label="操作人">
          {{ names.get(detail.actorId) }}
          <div class="identifier">{{ detail.actorId }}</div>
        </DescriptionsItem>
        <DescriptionsItem label="来源 IP">{{ detail.ip }}</DescriptionsItem>
        <DescriptionsItem label="操作类型"
          >{{ actionLabel(detail.action) }} <code class="muted">{{ detail.action }}</code></DescriptionsItem
        >
        <DescriptionsItem label="操作对象">{{ detail.object }}</DescriptionsItem>
        <DescriptionsItem label="变更前">
          <pre>{{ snapshot(detail.before) }}</pre>
        </DescriptionsItem>
        <DescriptionsItem label="变更后">
          <pre>{{ snapshot(detail.after) }}</pre>
        </DescriptionsItem>
      </template>
    </Descriptions>
    <template v-if="'state' in detail && detail.secureDesktop">
      <h3 class="events-title">安全桌面事件</h3>
      <Alert v-if="eventsError" type="error" show-icon :message="eventsError" />
      <ol v-else-if="events.length" class="events">
        <li v-for="fact in events" :key="fact.seq">
          <time class="muted">{{ formatTime(fact.atMs) }}</time>
          <strong>{{ factLabel(fact.type) }}</strong>
          <span class="muted">{{ fact.detail || '—' }}</span>
        </li>
      </ol>
      <p v-else class="muted">该会话没有进入过安全桌面。</p>
    </template>
  </Modal>

  <Modal
    v-if="selected && writable"
    open
    title="强制断开会话"
    ok-text="确认断开"
    cancel-text="取消"
    :ok-button-props="{ danger: true }"
    :confirm-loading="saving"
    :mask-closable="false"
    :cancel-button-props="{ disabled: saving }"
    :closable="!saving"
    :keyboard="!saving"
    @ok="terminate"
    @cancel="selected = undefined"
  >
    <p>
      确认断开 <strong>{{ selected.username }}</strong> 对
      <strong>{{ selected.deviceName }}</strong> 的远程会话？
    </p>
    <p class="muted identifier">{{ selected.id }}</p>
    <Alert
      type="warning"
      show-icon
      message="授权将立即撤销。设备收到通知后停止远控，实际结束时间以设备上报为准。"
    />
  </Modal>
</template>

<style scoped>
.visually-hidden {
  position: absolute;
  width: 1px;
  height: 1px;
  overflow: hidden;
  clip-path: inset(50%);
}
.lookup {
  width: 185px;
  max-width: 100%;
}
.dates {
  width: 362px;
  max-width: 100%;
}
.identifier,
pre {
  font:
    12px/1.65 ui-monospace,
    monospace;
  overflow-wrap: anywhere;
}
pre {
  white-space: pre-wrap;
  margin: 0;
}
strong {
  overflow-wrap: anywhere;
}
.events-title {
  margin: 16px 0 8px;
  font-size: 14px;
  font-weight: 600;
}
.events {
  margin: 0;
  padding: 0;
  list-style: none;
  display: grid;
  gap: 4px;
  font-size: 13px;
}
.events time {
  margin-right: 12px;
}
.events strong {
  margin-right: 8px;
}
</style>
