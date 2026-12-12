import { computed, onMounted, reactive, ref, watch } from 'vue';
import { message } from 'ant-design-vue';

import { me } from './api';
import { canManage } from './users-access';

// 三页均在全量数据上检索，然后由表格分页。
export function useInventory(fetchRows: () => Promise<void>, count: () => number) {
  const editable = computed(() => canManage(me.value?.role));
  const loading = ref(false);
  const saving = ref(false);
  const error = ref('');
  const formError = ref('');
  const busy = computed(() => loading.value || saving.value);
  const pagination = reactive({
    current: 1,
    pageSize: 10,
    showSizeChanger: true,
    showTotal: (total: number) => `共 ${total} 条`,
    onChange(page: number, pageSize: number) {
      pagination.current = page;
      pagination.pageSize = pageSize;
    },
  });

  watch(count, (total) => {
    const last = Math.max(1, Math.ceil(total / pagination.pageSize));
    if (pagination.current > last) pagination.current = last;
  });

  async function refresh() {
    if (loading.value) return;
    loading.value = true;
    error.value = '';
    try {
      await fetchRows();
    } catch (err) {
      error.value = (err as Error).message;
    } finally {
      loading.value = false;
    }
  }

  async function save(action: () => Promise<void>, success: string) {
    if (!editable.value || busy.value) return;
    saving.value = true;
    formError.value = '';
    try {
      await action();
      message.success(success);
      await refresh();
    } catch (err) {
      formError.value = (err as Error).message;
    } finally {
      saving.value = false;
    }
  }

  onMounted(refresh);
  return { editable, loading, saving, error, formError, busy, pagination, refresh, save };
}
