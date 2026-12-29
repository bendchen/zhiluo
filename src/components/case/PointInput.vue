<script setup lang="ts">
// 穴名输入：原生 datalist 只做字面子串匹配，无法把 zf/zhongfu 映射到「中府」。
// 这里换成候选下拉：汉字按穴名匹配，拉丁字母按全拼/简拼（含多音异读）匹配。
//
// appendMode（灸量 / 部位这类自由文本用）：选中的穴名**追加**到文本末尾
// （「肾俞、」→ 再选「命门」→「肾俞、命门、」），而不是整字段替换；
// 检索词只取最后一个分隔符（、，,;；空白）之后的部分，所以已输入的
// 「每穴2壮」等剂量文字不会污染候选。
import { computed, ref } from 'vue'
import { mShort } from '../../case/data.ts'
import { NATIONAL_INDEX, NATIONAL_NAMES } from '../../case/national-points.ts'
import { searchPoints } from '../../case/point-search.ts'

const props = defineProps<{ modelValue: string; placeholder?: string; appendMode?: boolean; disabled?: boolean }>()
const emit = defineEmits<{
  (e: 'update:modelValue', v: string): void
  (e: 'submit'): void
}>()

const NAMES = NATIONAL_NAMES
const open = ref(false)
const active = ref(0)
/** 尾段检索词：最后一个分隔符之后的内容 */
function tailQuery(s: string): string {
  const m = s.match(/[^、，,;；\s]*$/)
  return m ? m[0] : ''
}
const candidates = computed(() =>
  searchPoints(props.appendMode ? tailQuery(props.modelValue) : props.modelValue, NAMES, 8),
)
const show = computed(() => open.value && candidates.value.length > 0)

function onInput(e: Event) {
  if (props.disabled) return
  emit('update:modelValue', (e.target as HTMLInputElement).value)
  open.value = true
  active.value = 0
}

function pick(name: string) {
  if (props.disabled) return
  if (props.appendMode) {
    const q = tailQuery(props.modelValue)
    const base = props.modelValue.slice(0, props.modelValue.length - q.length)
    emit('update:modelValue', base + name + '、')
  } else {
    emit('update:modelValue', name)
  }
  open.value = false
}

function onKeydown(e: KeyboardEvent) {
  if (props.disabled) return
  if (e.key === 'Escape') {
    open.value = false
    return
  }
  if (!show.value) {
    if (e.key === 'Enter') {
      e.preventDefault()
      emit('submit')
    }
    return
  }
  if (e.key === 'ArrowDown') {
    e.preventDefault()
    active.value = (active.value + 1) % candidates.value.length
  } else if (e.key === 'ArrowUp') {
    e.preventDefault()
    active.value = (active.value - 1 + candidates.value.length) % candidates.value.length
  } else if (e.key === 'Enter') {
    e.preventDefault()
    pick(candidates.value[active.value])
  }
}

// 延迟关闭，给 mousedown.prevent 的候选项点击留时间
function onBlur() {
  window.setTimeout(() => { open.value = false }, 150)
}
</script>

<template>
  <div class="point-input">
    <input
      class="inp"
      :value="modelValue"
      :placeholder="placeholder || '如：中府（可输 zf / zhongfu）'"
      autocomplete="off"
      :disabled="disabled"
      @input="onInput"
      @focus="open = true"
      @blur="onBlur"
      @keydown="onKeydown"
    />
    <ul v-if="show" class="cands">
      <li
        v-for="(n, i) in candidates"
        :key="n"
        :class="{ active: i === active }"
        @mousedown.prevent="pick(n)"
      >
        <b>{{ n }}</b>
        <span class="meta">{{ NATIONAL_INDEX[n]?.code || 'EX' }} · {{ mShort(NATIONAL_INDEX[n]?.mer || 'EX') }}</span>
      </li>
      <li class="tip">↑↓ 选择 · Enter 确认 · Esc 关闭</li>
    </ul>
  </div>
</template>

<style scoped>
.point-input {
  position: relative;
  min-width: 0;
}
.inp {
  width: 100%;
  border: 1px solid var(--border);
  border-radius: 6px;
  background: var(--bg);
  color: var(--text);
  padding: 5px 8px;
  font-size: 13px;
  font-family: inherit;
  line-height: 1.5;
  outline: none;
}
.inp:focus {
  border-color: var(--accent);
}
.inp:disabled {
  opacity: 0.75;
}
.cands {
  position: absolute;
  top: calc(100% + 4px);
  left: 0;
  right: 0;
  z-index: 40;
  margin: 0;
  padding: 4px;
  list-style: none;
  max-height: 260px;
  overflow-y: auto;
  background: var(--bg);
  border: 1px solid var(--border);
  border-radius: 6px;
  box-shadow: 0 6px 20px rgb(0 0 0 / 14%);
}
.cands li {
  display: flex;
  justify-content: space-between;
  align-items: baseline;
  gap: 8px;
  padding: 5px 8px;
  border-radius: 4px;
  font-size: 13px;
  cursor: pointer;
}
.cands li.active {
  background: var(--bg-3);
}
.cands li.tip {
  justify-content: flex-start;
  color: var(--text-2);
  font-size: 11px;
  cursor: default;
  border-top: 1px solid var(--border);
  margin-top: 3px;
  padding-top: 6px;
}
.meta {
  color: var(--text-2);
  font-size: 11px;
  white-space: nowrap;
}
</style>
