import { computed, onMounted, ref, shallowRef } from 'vue';

import { allItems, api, type Page } from './api';

// 用户和两类组都只能按页查询。提交搜索时取全量，避免将当前页误作全部结果。
export function useDirectory<T extends { id: string }>(path: string, name: (row: T) => string) {
  const data = shallowRef<Page<T>>({ items: [], total: 0 });
  const loading = ref(false);
  const error = ref('');
  const page = ref(1);
  const size = ref(10);
  const query = ref('');
  let sequence = 0;

  async function refresh(): Promise<void> {
    const request = ++sequence;
    loading.value = true;
    error.value = '';
    try {
      const key = query.value.toLowerCase();
      let result: Page<T>;
      if (key) {
        const rows = await allItems<T>(path);
        const items = rows.filter(
          (row) => name(row).toLowerCase().includes(key) || row.id.toLowerCase().includes(key),
        );
        result = { items, total: items.length };
      } else {
        result = await api<Page<T>>(`${path}?page=${page.value}&pageSize=${size.value}`);
      }
      if (request !== sequence) return;
      const lastPage = Math.max(1, Math.ceil(result.total / size.value));
      if (page.value > lastPage) {
        page.value = lastPage;
        if (!key) return refresh();
      }
      data.value = result;
    } catch (e) {
      if (request !== sequence) return;
      data.value = { items: [], total: 0 };
      error.value = (e as Error).message;
    } finally {
      if (request === sequence) loading.value = false;
    }
  }

  function search(keyword = '') {
    query.value = keyword.trim();
    page.value = 1;
    void refresh();
  }

  const pagination = computed(() => ({
    current: page.value,
    pageSize: size.value,
    total: data.value.total,
    showTotal: (total: number) => `共 ${total} 条`,
    showSizeChanger: true,
    onChange(current: number, pageSize: number) {
      page.value = current;
      size.value = pageSize;
      if (!query.value) void refresh();
    },
  }));

  onMounted(refresh);
  return { data, loading, error, query, search, refresh, pagination };
}
