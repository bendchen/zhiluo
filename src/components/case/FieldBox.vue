<script setup lang="ts">
// 表单字段壳：标签 + 可选提示 + 控件插槽。
// 单独立出来是因为整个病例表单有 40+ 个字段，重复的 label/hint 结构会淹掉真正的内容。
defineProps<{ label: string; hint?: string }>()
</script>

<template>
  <div class="zf">
    <label>
      {{ label }}
      <span v-if="hint" class="hint">{{ hint }}</span>
    </label>
    <slot />
  </div>
</template>

<style scoped>
.zf {
  display: flex;
  flex-direction: column;
  gap: 5px;
  min-width: 0;
}
label {
  font-size: 12px;
  font-weight: 600;
  color: var(--text-2);
  display: flex;
  align-items: baseline;
  gap: 6px;
}
.hint {
  font-weight: 400;
  font-size: 11px;
  color: var(--text-2);
  opacity: 0.75;
}
</style>
