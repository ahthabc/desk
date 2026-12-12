<script setup lang="ts">
import { ref, onMounted } from 'vue';
import { Alert, Button, Modal, Switch, message } from 'ant-design-vue';
import { ShieldCheck } from 'lucide-vue-next';
import { api } from './api';
const current = ref<boolean>();
const saving = ref(false);
const confirm = ref(false);
const error = ref('');

async function settings(change = false) {
  error.value = '';
  saving.value = true;
  try {
    const value = await api<{ requireTotp: boolean }>(
      '/admin/settings',
      change ? 'PUT' : 'GET',
      change ? { requireTotp: !current.value } : undefined,
    );
    current.value = value.requireTotp;
    if (change) message.success('登录设置已更新');
  } catch (e) {
    error.value = (e as Error).message;
  } finally {
    confirm.value = saving.value = false;
  }
}
onMounted(() => settings());
</script>

<template>
  <section class="panel">
    <div class="toolbar">
      <ShieldCheck :size="20" color="#2659e9" />
      <strong>登录安全</strong>
    </div>
    <Alert v-if="error" :message="error" type="error" show-icon>
      <template #action><Button size="small" @click="settings()">重新加载</Button></template>
    </Alert>
    <div class="toolbar control">
      <div>
        <h3>强制两步验证（TOTP）</h3>
        <p class="muted">
          开启后，未绑定身份验证器的用户在下次登录时需要先绑定。关闭后，已绑定的用户仍需提供动态验证码。
        </p>
      </div>
      <Switch
        aria-label="强制两步验证"
        :checked="current"
        :disabled="current === undefined"
        :loading="saving"
        @change="confirm = true"
      />
    </div>
    <Modal
      v-model:open="confirm"
      :title="current ? '关闭强制两步验证？' : '开启强制两步验证？'"
      :ok-text="current ? '确认关闭' : '确认开启'"
      cancel-text="取消"
      :ok-button-props="{ danger: current }"
      :confirm-loading="saving"
      :closable="!saving"
      :mask-closable="false"
      @ok="settings(true)"
    >
      {{
        current
          ? '未绑定身份验证器的用户将可以只用密码登录。'
          : '未绑定的用户需要重新登录并绑定身份验证器才能继续使用。'
      }}
    </Modal>
  </section>
</template>

<style scoped>
.control {
  border-top: 1px solid #eef1f6;
  align-items: start;
  padding-block: 24px;
}
.control > div {
  flex: 1;
}
.control h3 {
  font-size: 15px;
  margin: 0 0 8px;
}
.control p {
  line-height: 1.8;
  max-width: 620px;
}
</style>
