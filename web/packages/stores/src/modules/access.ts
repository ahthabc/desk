// Desk 使用 Vben 的内存权限状态。刷新令牌仅由浏览器的 HttpOnly Cookie 持有。
import { defineStore } from 'pinia';

export interface Operator {
  id: string;
  username: string;
  role: 'super_admin' | 'admin' | 'auditor';
}

export const useAccessStore = defineStore('core-access', {
  state: () => ({
    accessToken: null as string | null,
    accessCodes: [] as string[],
    logoutPending: false,
    user: null as Operator | null,
  }),
});
