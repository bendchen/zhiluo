<script setup lang="ts">
// 数字步进（留针 / 行针用）。直接 `<input type="number">` 也能用，但这两个值在临床上是
// 「20 分钟左右微调」，加减按钮比键盘快；同时保留手输（特殊针法会用到 5 分钟的倍数以外）。
const props = defineProps<{ modelValue: number; min: number; max: number; unit: string }>()
const emit = defineEmits<{ (e: 'update:modelValue', v: number): void }>()

function set(v: number) {
  const n = Number.isFinite(v) ? Math.trunc(v) : props.min
  emit('update:modelValue', Math.min(props.max, Math.max(props.min, n)))
}
</script>

<template>
  <div class="stepper">
    <button type="button" :disabled="modelValue <= min" @click="set(modelValue - 1)">−</button>
    <input
      type="number"
      :value="modelValue"
      :min="min"
      :max="max"
      @input="set(Number(($event.target as HTMLInputElement).value))"
    />
    <button type="button" :disabled="modelValue >= max" @click="set(modelValue + 1)">＋</button>
    <span class="unit">{{ unit }}</span>
  </div>
</template>

<style scoped>
.stepper {
  display: flex;
  align-items: center;
  border: 1px solid var(--border);
  border-radius: 6px;
  overflow: hidden;
  background: var(--bg);
  height: 32px;
}
button {
  width: 28px;
  height: 100%;
  border: 0;
  background: var(--bg-2);
  color: var(--text-2);
  cursor: pointer;
  font-size: 14px;
  line-height: 1;
}
button:hover:not(:disabled) {
  background: var(--bg-3);
  color: var(--text);
}
button:disabled {
  opacity: 0.35;
  cursor: default;
}
input {
  width: 46px;
  border: 0;
  background: transparent;
  color: var(--text);
  text-align: center;
  font-size: 13px;
  font-variant-numeric: tabular-nums;
  outline: none;
}
input::-webkit-outer-spin-button,
input::-webkit-inner-spin-button {
  -webkit-appearance: none;
  margin: 0;
}
.unit {
  font-size: 11px;
  color: var(--text-2);
  padding-right: 8px;
}
</style>
