<script setup lang="ts">
import { onMounted, onUnmounted, ref, shallowRef } from 'vue';
import { Alert, Tag } from 'ant-design-vue';
import {
  Activity,
  ArrowUpRight,
  ChevronRight,
  ClipboardList,
  Clock3,
  KeyRound,
  Monitor,
  MonitorCheck,
  RefreshCw,
  ShieldCheck,
  UserPlus,
} from 'lucide-vue-next';
import dayjs from 'dayjs';
import { api, me, type Page, formatTime } from './api';
import { actionLabel, stateLabel, type AuditLog, type Session } from './records-model';

interface Summary {
  onlineDevices: number;
  activeSessions: number;
  pendingDevices: number;
}
const metrics = [
  { key: 'onlineDevices', label: '在线设备', icon: MonitorCheck, path: '/devices', color: 'blue' },
  { key: 'activeSessions', label: '进行中会话', icon: Activity, path: '/sessions', color: 'teal' },
  { key: 'pendingDevices', label: '待审批设备', icon: Clock3, path: '/devices?pending=1', color: 'orange' },
] as const;
const shortcuts = [
  ['用户管理', '/users', UserPlus],
  ['设备管理', '/devices', Monitor],
  ['入网令牌', '/tokens', KeyRound],
  ['授权策略', '/policies', ShieldCheck],
] as const;
const data = shallowRef<{ stats: Summary; sessions: Session[]; logs: AuditLog[]; time: string }>();
const pending = ref(false);
const error = ref('');
let timer: ReturnType<typeof setInterval>;

async function refresh() {
  if (pending.value) return;
  pending.value = true;
  try {
    const [stats, sessions, logs] = await Promise.all([
      api<Summary>('/admin/overview'),
      api<Page<Session>>('/admin/sessions?pageSize=5'),
      api<Page<AuditLog>>('/admin/audit-logs?pageSize=5'),
    ]);
    data.value = { stats, sessions: sessions.items, logs: logs.items, time: dayjs().format('HH:mm:ss') };
    error.value = '';
  } catch (e) {
    error.value = (e as Error).message;
  } finally {
    pending.value = false;
  }
}
onMounted(() => {
  void refresh();
  timer = setInterval(() => {
    if (!document.hidden) void refresh();
  }, 30_000);
});
onUnmounted(() => clearInterval(timer));
</script>

<template>
  <Teleport defer to="#page-actions">
    <button class="refresh" :disabled="pending" @click="refresh" aria-label="刷新概览">
      <span v-if="data">{{ data.time }} 更新</span><RefreshCw :size="15" :class="{ spinning: pending }" />
    </button>
  </Teleport>
  <div class="overview">
    <Alert v-if="error" type="error" :message="error" show-icon />
    <div class="stats">
      <RouterLink v-for="m in metrics" :key="m.key" :to="m.path" class="metric panel" :class="m.color">
        <span class="metric-icon"><component :is="m.icon" :size="23" /></span>
        <div>
          <span>{{ m.label }}</span
          ><b>{{ data?.stats[m.key] ?? '—' }}</b>
        </div>
        <ArrowUpRight :size="16" />
      </RouterLink>
    </div>
    <section class="shortcuts panel">
      <h2>快捷入口</h2>
      <RouterLink v-for="[title, path, icon] in shortcuts" :key="path" :to="path">
        <component :is="icon" :size="17" />{{ title }}
      </RouterLink>
    </section>
    <div class="recent">
      <section class="panel">
        <header>
          <h2>最近会话</h2>
          <RouterLink to="/sessions">全部会话 <ChevronRight :size="14" /></RouterLink>
        </header>
        <div v-if="data?.sessions.length" class="sessions">
          <div v-for="s in data.sessions" :key="s.id">
            <div class="device"><Monitor :size="18" /></div>
            <div>
              <strong>{{ s.deviceName }}</strong
              ><small>{{ s.username }} · {{ s.permission === 'control' ? '控制' : '仅查看' }}</small>
            </div>
            <time>{{ formatTime(s.issuedAtMs) }}</time>
            <Tag
              :color="s.state === 'established' ? 'success' : s.state === 'failed' ? 'error' : 'default'"
              >{{ stateLabel(s.state) }}</Tag
            >
          </div>
        </div>
        <div v-else class="empty">
          <div><Monitor :size="28" /></div>
          <strong>{{ data ? '暂无会话记录' : '等待会话数据' }}</strong>
          <span>用户发起远程连接后，会话将在这里显示</span>
        </div>
      </section>
      <section class="panel">
        <header>
          <h2>最近操作</h2>
          <RouterLink to="/audit-logs">全部日志 <ChevronRight :size="14" /></RouterLink>
        </header>
        <ul v-if="data?.logs.length">
          <li v-for="log in data.logs" :key="log.id">
            <strong>{{ actionLabel(log.action) }}</strong>
            <small :title="log.actorId"
              >{{ log.actorId === me?.id ? me?.username : log.actorId }} · {{ log.ip }}</small
            >
            <time :title="formatTime(log.atMs)">{{ dayjs(log.atMs).format('MM-DD HH:mm') }}</time>
          </li>
        </ul>
        <div v-else class="empty">
          <div><ClipboardList :size="27" /></div>
          <strong>{{ data ? '暂无操作日志' : '等待日志数据' }}</strong
          ><span>管理变更将在这里显示</span>
        </div>
      </section>
    </div>
  </div>
</template>

<style scoped>
.overview {
  display: grid;
  gap: 20px;
  grid-template-columns: minmax(0, 1fr);
}
.refresh {
  background: none;
  display: flex;
  align-items: center;
  gap: 10px;
  color: #687891;
  font-size: 13px;
  border: none;
}
.refresh:hover,
.shortcuts a:hover {
  color: #2659e9;
}
.spinning {
  animation: spin 1s linear infinite;
}
@keyframes spin {
  to {
    transform: rotate(360deg);
  }
}
.stats,
.recent {
  display: grid;
  gap: 20px;
  grid-template-columns: repeat(3, minmax(0, 1fr));
}
.metric {
  display: flex;
  align-items: center;
  gap: 20px;
  padding: 24px;
  position: relative;
  color: #586880;
  transition: border-color 0.2s;
}
.metric:hover {
  border-color: var(--accent);
}
.metric-icon,
.device,
.empty > div {
  display: grid;
  place-items: center;
  border-radius: 14px;
  color: var(--accent);
  background: var(--surface);
  width: 50px;
  height: 50px;
  flex: none;
}
.blue {
  --accent: #285ae5;
  --surface: #eaf0ff;
}
.teal {
  --accent: #079875;
  --surface: #def7ef;
}
.orange {
  --accent: #d98014;
  --surface: #fff1da;
}
.metric b {
  font-size: 32px;
  display: block;
  font-weight: 650;
  margin: 5px 0 0;
  line-height: 1.12;
  color: #142440;
  font-variant-numeric: tabular-nums;
}
.metric > svg {
  position: absolute;
  top: 20px;
  right: 20px;
  color: #92a0b8;
}
.shortcuts {
  display: flex;
  align-items: center;
  padding: 21px 24px;
  gap: 16px;
}
.shortcuts a {
  border-left: 1px solid #e6ecf5;
  display: flex;
  justify-content: center;
  align-items: center;
  flex: 1;
  gap: 10px;
  color: #394863;
  padding: 5px;
}
.shortcuts svg {
  color: #3462de;
}
h2 {
  font-size: 16px;
  font-weight: 600;
  margin: 0;
  color: #18253f;
}
.recent {
  grid-template-columns: minmax(0, 1.55fr) minmax(0, 1fr);
}
.recent header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 20px 24px;
  border-bottom: 1px solid #edf0f6;
}
header a {
  display: flex;
  align-items: center;
  gap: 4px;
  color: #325ed3;
  font-size: 13px;
}
ul {
  margin: 0;
  padding: 6px 22px;
}
li {
  list-style: none;
  padding: 13px 0 13px 20px;
  position: relative;
}
li::before {
  content: '';
  position: absolute;
  left: 1px;
  top: 20px;
  height: 7px;
  width: 7px;
  border-radius: 50%;
  background: #6692f6;
}
li:not(:last-child)::after {
  content: '';
  position: absolute;
  left: 4px;
  top: 31px;
  bottom: -16px;
  width: 1px;
  background: #e5ebf7;
}
small,
time {
  color: #71809b;
  font-size: 12px;
}
li time {
  position: absolute;
  right: 0;
  top: 15px;
}
small,
strong {
  display: block;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
strong {
  font-weight: 550;
}
small {
  margin-top: 3px;
}
.empty {
  display: flex;
  padding: 32px 16px;
  min-height: 295px;
  height: calc(100% - 65px);
  text-align: center;
  align-items: center;
  justify-content: center;
  flex-direction: column;
  gap: 6px;
  color: #7c8ca4;
  font-size: 13px;
}
.empty strong {
  font-size: 15px;
  color: #3a4d6a;
}
.empty > div,
.device {
  background: #f0f5ff;
  color: #7594d8;
}
.empty > div {
  margin-bottom: 10px;
  width: 60px;
  height: 60px;
  border-radius: 20px;
}
.sessions {
  padding: 6px 22px;
}
.sessions > div {
  padding: 13px 0;
  display: grid;
  grid-template-columns: 34px minmax(0, 1fr) auto 64px;
  gap: 12px;
  align-items: center;
}
.sessions > div + div {
  border-top: 1px solid #f0f3f9;
}
.device {
  height: 34px;
  width: 34px;
  border-radius: 9px;
}
@media (max-width: 1140px) {
  .metric {
    gap: 12px;
    padding: 20px 16px;
  }
  .recent {
    grid-template-columns: minmax(0, 1fr);
  }
  .empty {
    min-height: 190px;
  }
}
@media (max-width: 700px) {
  .overview,
  .stats,
  .recent {
    gap: 12px;
  }
  .metric {
    flex-direction: column;
    align-items: flex-start;
    gap: 9px;
    font-size: 12px;
    padding: 14px;
  }
  .metric > svg {
    display: none;
  }
  .metric-icon {
    width: 34px;
    height: 34px;
    border-radius: 9px;
  }
  .metric-icon svg {
    width: 18px;
  }
  .metric b {
    font-size: 25px;
  }
  .shortcuts {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 10px;
    padding: 14px;
  }
  .shortcuts a {
    border: none;
    justify-content: flex-start;
  }
  .shortcuts h2 {
    display: none;
  }
  .sessions time {
    display: none;
  }
  .sessions > div {
    grid-template-columns: 34px minmax(0, 1fr) 64px;
  }
}
</style>
