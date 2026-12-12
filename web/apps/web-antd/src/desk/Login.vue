<script setup lang="ts">
import { ref, shallowRef } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import { Alert, Button, Input, InputPassword, QRCode } from 'ant-design-vue';
import { ArrowLeft, ArrowRight, KeyRound, LockKeyhole, UserRound } from 'lucide-vue-next';
import { login, verify } from './api';
import { loginDestination, loginError } from '../router';

const router = useRouter();
const route = useRoute();
const username = ref('');
const password = ref('');
const code = ref('');
const challenge = shallowRef<Awaited<ReturnType<typeof login>>>(null);
const busy = ref(false);
const error = ref(loginError.value);
loginError.value = '';

function reset() {
  password.value = code.value = error.value = '';
  challenge.value = null;
}

async function submit() {
  if (busy.value) return;
  busy.value = true;
  error.value = '';
  try {
    if (challenge.value) {
      await verify(challenge.value.step, challenge.value.challengeToken, code.value);
    } else {
      challenge.value = await login(username.value.trim(), password.value);
      password.value = '';
      if (challenge.value) return;
    }
    reset();
    await router.replace(loginDestination(route.query.redirect));
  } catch (e) {
    // 服务端每次验证都会消费挑战，不能用相同的令牌再试一次。
    const retry = !!challenge.value;
    reset();
    error.value = (e as Error).message + (retry ? '，请重新输入密码。' : '');
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <main class="sign-in">
    <section class="hero">
      <div class="brand"><img width="42" alt="" src="/desk.svg" />Desk</div>
      <div class="scene">
        <img src="/workspace.svg" alt="" />
        <h2>远程桌面管理中心</h2>
        <p>统一管理设备、访问权限和远程会话</p>
      </div>
    </section>
    <div class="credentials">
      <form @submit.prevent="submit">
        <div class="brand narrow"><img width="37" alt="" src="/desk.svg" />Desk</div>
        <template v-if="!challenge">
          <h1>登录管理后台</h1>
          <p>请输入管理员或审计员账号</p>
          <label for="username">用户名</label>
          <Input
            id="username"
            v-model:value="username"
            autocomplete="username"
            required
            placeholder="请输入用户名"
            :maxlength="64"
            size="large"
          >
            <template #prefix><UserRound :size="18" /></template>
          </Input>
          <label for="password">密码</label>
          <InputPassword
            id="password"
            v-model:value="password"
            autocomplete="current-password"
            required
            placeholder="请输入密码"
            size="large"
          >
            <template #prefix><LockKeyhole :size="18" /></template>
          </InputPassword>
        </template>
        <template v-else>
          <button class="back" type="button" :disabled="busy" @click="reset">
            <ArrowLeft :size="16" /> 返回登录
          </button>
          <template v-if="challenge.step === 'setup'">
            <h1>绑定身份验证器</h1>
            <p>使用身份验证器扫描二维码，或手动输入下方密钥。</p>
            <QRCode type="svg" :size="184" :value="challenge.uri" style="margin: 0 auto 14px" />
            <code>{{ challenge.secret }}</code>
          </template>
          <template v-else>
            <h1>两步验证</h1>
            <p>请输入身份验证器为 {{ username }} 生成的 6 位动态验证码。</p>
          </template>
          <label for="code">动态验证码</label>
          <Input
            id="code"
            v-model:value="code"
            size="large"
            required
            inputmode="numeric"
            autocomplete="one-time-code"
            placeholder="6 位数字"
            pattern="[0-9]{6}"
            :maxlength="6"
          >
            <template #prefix><KeyRound :size="18" /></template>
          </Input>
        </template>
        <Alert v-if="error" type="error" :message="error" role="alert" show-icon style="margin-top: 20px" />
        <Button html-type="submit" block type="primary" size="large" :loading="busy">
          {{ !challenge ? '登录' : challenge.step === 'setup' ? '确认绑定' : '验证并登录' }}
          <ArrowRight v-if="!busy" :size="17" />
        </Button>
      </form>
    </div>
  </main>
</template>

<style scoped>
.sign-in {
  min-height: 100dvh;
  background: #fff;
  display: grid;
  grid-template-columns: 52% 48%;
  padding: 20px;
}
.hero {
  position: relative;
  border-radius: 24px;
  color: white;
  background:
    radial-gradient(ellipse at 70% 65%, #478bf3 0, transparent 55%),
    linear-gradient(140deg, #142c94, #275bea 58%, #224dc0);
  display: grid;
  place-items: center;
  min-height: 650px;
  overflow: hidden;
}
.hero:before {
  content: '';
  position: absolute;
  inset: 0;
  background-image: radial-gradient(circle, #ebf6ff44 1px, transparent 1px);
  background-size: 24px 24px;
  mask-image: linear-gradient(145deg, transparent 10%, #0006, transparent 95%);
}
.hero .brand {
  position: absolute;
  top: 38px;
  left: 42px;
  font-size: 29px;
  color: white;
}
.hero .brand img {
  box-shadow: 0 0 0 1px #ffffff52;
  border-radius: 12px;
}
.scene {
  z-index: 1;
  text-align: center;
  width: 100%;
  padding: 56px 0 18px;
}
.scene img {
  display: block;
  width: 90%;
  max-width: 640px;
  max-height: 53vh;
  margin: 0 auto 20px;
}
.scene h2 {
  font-size: clamp(24px, 2.1vw, 34px);
  font-weight: 600;
  letter-spacing: 0.04em;
  color: white;
  margin: 0 0 14px;
}
.scene p {
  color: #dce9ff;
  font-size: 15px;
  letter-spacing: 0.06em;
}
.credentials {
  display: grid;
  place-items: center;
  padding: 45px 10%;
}
form {
  width: 100%;
  max-width: 380px;
}
form h1 {
  font-size: 29px;
  font-weight: 650;
  margin-bottom: 10px;
}
form p {
  color: #71809a;
  margin-bottom: 34px;
  font-size: 15px;
}
form label {
  display: block;
  margin: 22px 0 9px;
  color: #293956;
  font-weight: 550;
}
form .ant-input-affix-wrapper {
  font-size: 15px;
  height: 48px;
  padding: 0 14px;
  border-radius: 10px;
}
form :deep(.ant-input-prefix) {
  margin-right: 11px;
  color: #8290a8;
}
form .ant-btn-primary {
  height: 48px;
  margin-top: 32px;
  font-weight: 550;
  border-radius: 10px;
}
.back {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  color: #2554ce;
  border: none;
  background: none;
  padding: 0;
  margin-bottom: 26px;
}
code {
  display: block;
  text-align: center;
  font-size: 14px;
  padding: 10px;
  word-break: break-all;
  background: #f3f6fc;
  border-radius: 8px;
  user-select: all;
}
@media (max-width: 780px) {
  .sign-in {
    display: block;
    padding: 0;
  }
  .hero {
    display: none;
  }
  .credentials {
    padding: 48px 7%;
    min-height: 93dvh;
  }
  .credentials .brand {
    margin-bottom: 44px;
  }
}
</style>
