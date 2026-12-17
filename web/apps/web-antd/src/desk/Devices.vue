<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, shallowRef, watch } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import {
  Alert,
  Badge,
  Button,
  Descriptions,
  DescriptionsItem,
  Form,
  FormItem,
  Input,
  InputSearch,
  message,
  Modal,
  Select,
  Table,
  Tag,
} from 'ant-design-vue';
import { RefreshCw } from 'lucide-vue-next';

import { allItems, api, formatTime } from './api';
import {
  checkedName,
  type Device,
  filterDevices,
  missingPermissions,
  remoteControlLabel,
  secureDesktopCapable,
  secureDesktopLabel,
  serviceLogBlock,
  serviceLogText,
  stateAction,
} from './devices-admin';
import { useInventory } from './devices-list';

const path = '/admin/devices';
const router = useRouter();
const route = useRoute();
const states = {
  active: { label: '已启用', color: 'green' },
  pending: { label: '待审批', color: 'orange' },
  disabled: { label: '已禁用', color: 'default' },
};
const filters = [
  { label: '全部状态', value: 'all' },
  ...Object.entries(states).map(([value, { label }]) => ({ value, label })),
];
const permissionLabels = { granted: '已授权', denied: '未授权', unknown: '未知或不适用' };
const enrollmentLabels = { approval: '人工审批', desktop: '客户端登录', token: '入网令牌' };
const actions = {
  approve: '批准',
  enable: '启用',
  disable: '禁用',
  delete: '删除',
  rename: '改名',
  secureOn: '开启安全桌面访问',
  secureOff: '关闭安全桌面访问',
};
type Action = keyof typeof actions;
const impact = {
  approve: '批准后设备将启用。远程连接仍需用户授权和设备端允许。',
  enable: '启用后，拥有访问权限的用户可在设备端允许时重新连接。',
  disable: '禁用将断开当前会话，并阻止新的连接。',
  delete: '这将断开当前会话并移除设备的组成员关系。删除后需重新入网。',
  secureOn:
    '开启后，拥有完全控制权限的用户可在 Windows 登录界面、锁屏和 UAC 提示上远程操作，无需本机确认。被控端需为支持此功能的独立服务版本。',
  secureOff: '关闭后立即断开使用安全桌面许可的会话，锁屏和 UAC 提示恢复为暂停。',
};

const keyword = ref('');
const state = computed<Device['state'] | 'all'>({
  get() {
    const { pending, state } = route.query;
    if (pending === '1') return 'pending';
    return state === 'active' || state === 'disabled' ? state : 'all';
  },
  set(value) {
    void router.replace({
      query: {
        ...route.query,
        pending: value === 'pending' ? '1' : undefined,
        state: value === 'active' || value === 'disabled' ? value : undefined,
      },
    });
  },
});

const devices = shallowRef<Device[]>([]);
const detail = ref<Device>();
const rows = computed(() =>
  filterDevices(devices.value, state.value, keyword.value).map((d) => ({
    ...d,
    status: states[d.state],
    transition: stateAction[d.state],
    missing: missingPermissions(d),
  })),
);
const { editable, loading, error, formError, saving, busy, pagination, refresh, save } = useInventory(
  async () => {
    devices.value = await allItems<Device>(path);
    if (detail.value) detail.value = devices.value.find((d) => d.id === detail.value?.id);
  },
  () => rows.value.length,
);
watch([keyword, state], () => {
  pagination.current = 1;
});

const columns = computed(() => [
  { title: '设备名称', key: 'name', width: 195 },
  { title: '操作系统', key: 'os', width: 145 },
  { title: '设备状态', key: 'state', width: 105 },
  { title: '在线状态', key: 'online', width: 100 },
  { title: '远程控制', key: 'remoteControl', width: 100 },
  { title: '权限缺失', key: 'permissions', width: 145 },
  { title: '最后在线', key: 'lastOnline', width: 185 },
  { title: '操作', key: 'actions', width: editable.value ? 210 : 85 },
]);

async function showDetails(id: string) {
  if (busy.value) return;
  loading.value = true;
  try {
    detail.value = await api<Device>(`${path}/${id}`);
  } catch (err) {
    message.error((err as Error).message);
  } finally {
    loading.value = false;
  }
}

// 日志只在这个弹窗里，关掉即丢弃：服务端不保存，这里也不保存。
const log = ref<{ device: Device; text: string }>();
const reading = ref(false);
async function readLog(device: Device) {
  if (reading.value) return;
  reading.value = true;
  try {
    const { lines } = await api<{ lines: string[] }>(`${path}/${device.id}/log`, 'POST');
    log.value = { device, text: serviceLogText(lines) };
  } catch (err) {
    message.error((err as Error).message);
  } finally {
    reading.value = false;
  }
}
async function copyLog() {
  if (!log.value) return;
  try {
    await navigator.clipboard.writeText(log.value.text);
    message.success('已复制');
  } catch {
    message.error('复制失败，请手动选择文本');
  }
}

const selected = ref<Device>();
let timer: ReturnType<typeof setInterval>;
onMounted(() => {
  timer = setInterval(() => {
    if (!document.hidden && !busy.value && !selected.value && !log.value) void refresh();
  }, 10_000);
});
onUnmounted(() => clearInterval(timer));

const action = ref<Action>('rename');
const name = ref('');
function promptAction(device: Device, next: Action) {
  formError.value = '';
  selected.value = device;
  name.value = device.name;
  action.value = next;
}
function submit() {
  const device = selected.value;
  if (!device) return;
  const url = `${path}/${device.id}`;
  const op = action.value;
  void save(async () => {
    if (op === 'delete') await api(url, 'DELETE');
    else if (op === 'rename') await api(url, 'PATCH', { name: checkedName(name.value) });
    else if (op === 'secureOn' || op === 'secureOff')
      detail.value = await api<Device>(`${url}/secure-desktop`, 'POST', { enabled: op === 'secureOn' });
    else await api(`${url}/${op}`, 'POST');
    selected.value = undefined;
  }, `设备已${actions[op]}`);
}
</script>

<template>
  <div class="panel">
    <div class="toolbar">
      <InputSearch
        v-model:value="keyword"
        allow-clear
        placeholder="搜索设备名称、主机名或编号"
        style="width: 280px; max-width: 100%"
      />
      <Select v-model:value="state" aria-label="设备状态" :options="filters" style="width: 130px" />
      <div class="spacer"></div>
      <Button title="刷新" aria-label="刷新" :loading="loading" :disabled="saving" @click="refresh">
        <template #icon><RefreshCw :size="16" /></template>
      </Button>
    </div>
    <Alert v-if="error" show-icon type="error" :message="error" />
    <Table
      row-key="id"
      :columns="columns"
      :data-source="rows"
      :loading="loading && !devices.length"
      :pagination="pagination"
      :scroll="{ x: editable ? 1185 : 1060 }"
    >
      <template #emptyText>{{
        state === 'pending' && !keyword ? '暂无待审批设备' : '暂无匹配设备'
      }}</template>
      <template #bodyCell="{ column, record }">
        <template v-if="column.key === 'name'">
          <strong>{{ record.name }}</strong>
          <div v-if="record.hostname !== record.name" class="muted">{{ record.hostname }}</div>
        </template>
        <template v-else-if="column.key === 'os'">
          {{ record.os }}
          <div class="muted">{{ record.osVersion }}</div>
        </template>
        <Tag v-else-if="column.key === 'state'" :color="record.status.color">{{ record.status.label }}</Tag>
        <Badge
          v-else-if="column.key === 'online'"
          :status="record.online ? 'success' : 'default'"
          :text="record.online ? '在线' : '离线'"
        />
        <template v-else-if="column.key === 'remoteControl'">
          <span :class="{ muted: record.remoteControlAllowed == null }">{{
            remoteControlLabel(record.remoteControlAllowed)
          }}</span>
        </template>
        <template v-else-if="column.key === 'permissions'">
          <Tag v-for="missing in record.missing" :key="missing" color="warning">{{ missing }}</Tag>
          <span v-if="!record.missing.length" class="muted">—</span>
        </template>
        <template v-else-if="column.key === 'lastOnline'">{{ formatTime(record.lastOnlineMs) }}</template>
        <template v-else-if="column.key === 'actions'">
          <Button type="link" size="small" :disabled="busy" @click="showDetails(record.id)">详情</Button>
          <template v-if="editable">
            <Button
              type="link"
              size="small"
              :disabled="busy"
              @click="promptAction(record as Device, 'rename')"
              >改名</Button
            >
            <Button
              type="link"
              size="small"
              :disabled="busy"
              :danger="record.transition === 'disable'"
              @click="promptAction(record as Device, record.transition)"
            >
              {{ actions[record.transition as Action] }}
            </Button>
            <Button
              type="link"
              size="small"
              danger
              :disabled="busy"
              @click="promptAction(record as Device, 'delete')"
              >删除</Button
            >
          </template>
        </template>
      </template>
    </Table>
  </div>

  <Modal v-if="detail" open title="设备详情" :footer="null" :width="580" @cancel="detail = undefined">
    <Descriptions
      size="small"
      bordered
      :column="1"
      :label-style="{ width: '118px' }"
      :content-style="{ overflowWrap: 'anywhere' }"
    >
      <DescriptionsItem label="设备名称">{{ detail.name }}</DescriptionsItem>
      <DescriptionsItem label="设备编号">{{ detail.id }}</DescriptionsItem>
      <DescriptionsItem label="主机名">{{ detail.hostname }}</DescriptionsItem>
      <DescriptionsItem label="操作系统">{{ detail.os }} {{ detail.osVersion }}</DescriptionsItem>
      <DescriptionsItem label="客户端版本">{{ detail.clientVersion || '—' }}</DescriptionsItem>
      <DescriptionsItem label="设备状态"
        >{{ states[detail.state].label }} · {{ detail.online ? '在线' : '离线' }}</DescriptionsItem
      >
      <DescriptionsItem label="远程控制">{{
        remoteControlLabel(detail.remoteControlAllowed)
      }}</DescriptionsItem>
      <DescriptionsItem v-if="secureDesktopCapable(detail)" label="安全桌面访问">
        {{ secureDesktopLabel(detail) }}
        <Button
          v-if="editable"
          size="small"
          type="link"
          :danger="detail.secureDesktopAccess"
          :disabled="saving"
          @click="promptAction(detail, detail.secureDesktopAccess ? 'secureOff' : 'secureOn')"
          >{{ detail.secureDesktopAccess ? '关闭' : '开启' }}</Button
        >
      </DescriptionsItem>
      <!-- 被控端系统服务的日志。按需调阅，每次调阅记入操作日志。 -->
      <DescriptionsItem label="服务日志">
        <Button
          v-if="!serviceLogBlock(detail)"
          size="small"
          type="link"
          style="padding-left: 0"
          :loading="reading"
          @click="readLog(detail)"
          >调阅</Button
        >
        <span v-else class="muted">{{ serviceLogBlock(detail) }}</span>
      </DescriptionsItem>
      <!-- 经待审批流程登记的客户端本机设备，登记方式与独立服务相同；在线时按它实际是什么标。 -->
      <DescriptionsItem label="入网方式">{{
        enrollmentLabels[detail.desktopClient ? 'desktop' : detail.method]
      }}</DescriptionsItem>
      <DescriptionsItem label="入网时间">{{ formatTime(detail.enrolledAtMs) }}</DescriptionsItem>
      <DescriptionsItem label="最后在线">{{ formatTime(detail.lastOnlineMs) }}</DescriptionsItem>
      <DescriptionsItem label="屏幕录制">{{
        permissionLabels[detail.macosScreenRecording]
      }}</DescriptionsItem>
      <DescriptionsItem label="辅助功能">{{
        permissionLabels[detail.macosAccessibility]
      }}</DescriptionsItem>
      <DescriptionsItem label="设备公钥"
        ><code>{{ detail.publicKey }}</code></DescriptionsItem
      >
    </Descriptions>
  </Modal>

  <Modal
    v-if="log"
    open
    :title="'服务日志 · ' + log.device.name"
    :width="860"
    @cancel="log = undefined"
  >
    <pre class="service-log">{{ log.text }}</pre>
    <p class="muted">被控机系统服务最近的记录，时间为 UTC。内容不在服务端保存，本次调阅已记入操作日志。</p>
    <template #footer>
      <Button :loading="reading" @click="readLog(log.device)">重新调阅</Button>
      <Button @click="copyLog">复制</Button>
      <Button type="primary" @click="log = undefined">关闭</Button>
    </template>
  </Modal>

  <Modal
    v-if="selected && editable"
    open
    :title="action.startsWith('secure') ? actions[action] : actions[action] + '设备'"
    :confirm-loading="saving"
    :ok-text="action === 'rename' ? '保存' : actions[action]"
    :ok-button-props="{ danger: action === 'delete' || action === 'disable' }"
    :cancel-button-props="{ disabled: saving }"
    :closable="!saving"
    :keyboard="!saving"
    :mask-closable="false"
    @cancel="selected = undefined"
    @ok="submit"
  >
    <Form v-if="action === 'rename'" layout="vertical" @finish="submit">
      <FormItem required label="设备名称" html-for="device-name">
        <Input id="device-name" v-model:value="name" placeholder="输入新的设备名称" :disabled="saving" />
      </FormItem>
    </Form>
    <template v-else>
      <p v-if="action.startsWith('secure')" style="overflow-wrap: anywhere">
        确认为设备「{{ selected.name }}」{{ actions[action] }}？
      </p>
      <p v-else style="overflow-wrap: anywhere">确认{{ actions[action] }}设备「{{ selected.name }}」？</p>
      <p class="muted">{{ selected.hostname }} · {{ selected.id }}</p>
      <p v-if="action === 'approve'" style="overflow-wrap: anywhere">
        设备公钥　<code>{{ selected.publicKey }}</code>
      </p>
      <Alert
        show-icon
        :type="action === 'delete' || action === 'disable' || action === 'secureOn' ? 'warning' : 'info'"
        :message="impact[action]"
      />
    </template>
    <Alert v-if="formError" type="error" show-icon :message="formError" />
  </Modal>
</template>

<style scoped>
.service-log {
  max-height: 56vh;
  padding: 12px;
  overflow: auto;
  font-size: 12px;
  line-height: 1.6;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  background: rgb(0 0 0 / 4%);
  border-radius: 6px;
}
</style>
