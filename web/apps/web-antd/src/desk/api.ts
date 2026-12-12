import { useAccessStore } from '@vben/stores';
import { createPinia, storeToRefs } from 'pinia';
import dayjs from 'dayjs';
import { createClient } from './client';

export const pinia = createPinia();
export const access = useAccessStore(pinia);
export const { user: me } = storeToRefs(access);
const stampKey = 'desk.session';
const client = createClient(access, fetch, {
  read: () => localStorage.getItem(stampKey) ?? '',
  write: (value) => localStorage.setItem(stampKey, value),
});
window.addEventListener('storage', (event) => {
  if (event.key === stampKey || event.key === null) client.syncSession();
});
export const { api, login, logout, restore, verify } = client;
export type Page<T> = { items: T[]; total: number };

export async function allItems<T>(path: string) {
  const rows: T[] = [];
  for (let page = 1; ; page++) {
    const result = await api<Page<T>>(
      path + (path.includes('?') ? '&' : '?') + 'pageSize=100&page=' + page,
    );
    rows.push(...result.items);
    if (!result.items.length || rows.length >= result.total) return rows;
  }
}

export function formatTime(ms?: number) {
  return ms ? dayjs(ms).format('YYYY-MM-DD HH:mm:ss') : '—';
}
