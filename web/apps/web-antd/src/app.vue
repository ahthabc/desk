<script setup lang="ts">
import { ref, watch } from 'vue';
import { useRoute } from 'vue-router';
import { Button, ConfigProvider, Drawer } from 'ant-design-vue';
import zhCN from 'ant-design-vue/es/locale/zh_CN';
import { ChevronRight, LogOut, Menu, PanelLeftClose, PanelLeftOpen } from 'lucide-vue-next';
import { access, me, logout } from './desk/api';
import { roleLabels } from './desk/users-access';
import Sidebar from './desk/Sidebar.vue';

const route = useRoute();
const drawer = ref(false);
const signingOut = ref(false);
const compact = ref(false);
const theme = {
  token: {
    colorPrimary: '#2659e9',
    colorText: '#1b2940',
    colorTextSecondary: '#60708b',
    colorBorder: '#d7dfec',
    borderRadius: 8,
    controlHeight: 36,
    fontFamily: 'Inter, -apple-system, BlinkMacSystemFont, "PingFang SC", "Microsoft YaHei", sans-serif',
  },
};
watch(
  () => route.path,
  () => {
    drawer.value = false;
  },
);

async function signOut() {
  signingOut.value = true;
  try {
    await logout();
  } catch {
    /* 退出标记保留，恢复网络后可以再次提交。 */
  } finally {
    signingOut.value = false;
  }
}
</script>

<template>
  <ConfigProvider :theme="theme" :locale="zhCN" :auto-insert-space-in-button="false">
    <div v-if="access.logoutPending" class="starting">
      <span v-if="signingOut">正在退出登录…</span>
      <template v-else>
        <span role="alert">尚未确认退出，请检查网络连接。</span>
        <Button type="primary" @click="signOut">重试退出</Button>
      </template>
    </div>
    <RouterView v-else-if="route.path === '/login'" />
    <div v-else-if="me" :class="['console', { compact }]">
      <aside class="rail"><Sidebar :compact="compact" /></aside>
      <Drawer
        v-model:open="drawer"
        placement="left"
        :width="244"
        :closable="false"
        :body-style="{ padding: 0 }"
      >
        <Sidebar @select="drawer = false" />
      </Drawer>
      <div class="workspace">
        <header class="topbar">
          <button
            class="square wide"
            :aria-label="compact ? '展开侧栏' : '收起侧栏'"
            @click="compact = !compact"
          >
            <component :is="compact ? PanelLeftOpen : PanelLeftClose" :size="19" />
          </button>
          <button class="square narrow" aria-label="展开导航" @click="drawer = true">
            <Menu :size="21" />
          </button>
          <span class="crumb">{{ route.meta.group }}</span>
          <ChevronRight class="crumb" :size="14" />
          <span>{{ route.meta.title }}</span>
          <span class="spacer" />
          <div class="avatar">{{ me.username.slice(0, 1).toUpperCase() }}</div>
          <div class="identity">
            <strong>{{ me.username }}</strong
            ><small>{{ roleLabels[me.role] }}</small>
          </div>
          <button class="square" aria-label="退出登录" title="退出登录" @click="signOut">
            <LogOut :size="17" />
          </button>
        </header>
        <main>
          <div class="page-heading">
            <h1>{{ route.meta.title }}</h1>
            <div id="page-actions"></div>
          </div>
          <RouterView :key="route.path" />
        </main>
      </div>
    </div>
    <div v-else class="starting" role="status"><img width="40" alt="Desk" src="/desk.svg" />正在加载…</div>
  </ConfigProvider>
</template>
