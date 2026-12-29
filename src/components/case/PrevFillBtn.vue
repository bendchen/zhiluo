<script setup lang="ts">
// 复诊字段级「带入上诊内容」按钮：按路径白名单从上诊完整文书拷值，
// 只带入有值的项，带入后由医生按本诊修改；点击冒泡到 CaseForm 外层标脏。
import { computed } from 'vue'
import { copyPrevFields, hasPrevValue } from '../../case/prev-fill.ts'
import type { CaseDoc } from '../../case/types.ts'

const props = withDefaults(
  defineProps<{
    doc: CaseDoc
    prevDoc?: CaseDoc | null
    paths: string | string[]
    disabled?: boolean
    label?: string
  }>(),
  { prevDoc: null, disabled: false, label: '带入上诊内容' },
)

const emit = defineEmits<{ (e: 'notice', msg: string): void }>()
const list = computed(() => (Array.isArray(props.paths) ? props.paths : [props.paths]))
const available = computed(() => !!props.prevDoc && list.value.some((p) => hasPrevValue(props.prevDoc!, p)))

function fill() {
  if (!props.prevDoc || props.disabled || !available.value) return
  const n = copyPrevFields(props.doc, props.prevDoc, list.value)
  emit('notice', n ? `已带入上诊 ${n} 项 —— 请按本诊核对修改` : '上诊这几项均为空')
}
</script>

<template>
  <button
    v-if="prevDoc"
    type="button"
    class="prev-fill"
    title="从上诊带入本项内容，带入后请按本诊核对修改"
    :disabled="disabled || !available"
    @click="fill"
  >
    {{ label }}
  </button>
</template>

<style scoped>
.prev-fill {
  border: 1px solid var(--border);
  background: var(--bg-2);
  color: var(--accent);
  border-radius: 999px;
  padding: 2px 8px;
  font-size: 10.5px;
  line-height: 1.4;
  white-space: nowrap;
  cursor: pointer;
  font-family: inherit;
  font-weight: 400;
}
.prev-fill:hover:not(:disabled) {
  border-color: var(--accent);
}
.prev-fill:disabled {
  opacity: 0.45;
  cursor: default;
}
</style>
