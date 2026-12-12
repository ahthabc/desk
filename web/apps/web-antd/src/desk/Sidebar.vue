<script setup lang="ts">
import { menu } from '../router';
defineProps<{ compact?: boolean }>();
defineEmits<{ select: [] }>();
</script>

<template>
  <div class="sidebar">
    <RouterLink class="brand" aria-label="Desk 概览" to="/overview" @click="$emit('select')">
      <img width="34" height="34" src="/desk.svg" alt="" /><span v-if="!compact">Desk</span>
    </RouterLink>
    <nav aria-label="主要功能">
      <template v-for="(item, index) in menu" :key="item.path">
        <div v-if="item.meta?.group !== menu[index - 1]?.meta?.group" class="section-title">
          {{ compact ? '' : item.meta?.group }}
        </div>
        <RouterLink
          :to="item.path"
          :title="item.meta?.title"
          :aria-label="item.meta?.title"
          @click="$emit('select')"
        >
          <component :is="item.meta?.icon" :size="18" :stroke-width="1.8" />
          <span v-if="!compact">{{ item.meta?.title }}</span>
        </RouterLink>
      </template>
    </nav>
  </div>
</template>
