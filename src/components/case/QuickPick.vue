<script setup lang="ts">
// 快速录入：舌象 / 脉象 / 月经婚育（模板 `.f.tp` + `details.quick` 结构）。
// 可自由输入（直接 v-model 到字符串字段），也可展开常用项点选追加/移除；
// 未列出的词点「＋ 追加」或回车写入「自定义」组，同样可再点移除。
// 字符串里的条目用「，」连接（与模板 splitTerms / addQuick 同口径）。
import { computed, ref } from 'vue'
import { QUICK, QUICK_LB, splitTerms } from '../../case/options.ts'

const props = defineProps<{
  modelValue: string
  /** QUICK 的键：exam.tongue / exam.pulse / history.menses */
  path: string
  placeholder?: string
  summary: string
  disabled?: boolean
}>()
const emit = defineEmits<{ (e: 'update:modelValue', v: string): void }>()

const groups = computed(() => QUICK[props.path] || [])
const lb = computed(() => QUICK_LB[props.path] || ['输入自定义项，回车追加', '自定义项'])
const known = computed(() => new Set(groups.value.flatMap((g) => g[1])))
const terms = computed(() => splitTerms(props.modelValue))
const customTerms = computed(() => terms.value.filter((t) => !known.value.has(t)))
const draft = ref('')

const has = (t: string) => terms.value.includes(t)

function setTerms(list: string[]) {
  emit('update:modelValue', list.join('，'))
}

function toggle(t: string) {
  if (props.disabled) return
  const list = terms.value.slice()
  const i = list.indexOf(t)
  if (i >= 0) list.splice(i, 1)
  else list.push(t)
  setTerms(list)
}

function add() {
  if (props.disabled) return
  const parts = splitTerms(draft.value)
  if (!parts.length) return
  const list = terms.value.slice()
  parts.forEach((p) => {
    if (!list.includes(p)) list.push(p)
  })
  setTerms(list)
  draft.value = ''
}
</script>

<template>
  <details class="quick">
    <summary>{{ summary }}</summary>
    <div v-for="[gname, items] in groups" :key="gname" class="quick-group">
      <span class="quick-label">{{ gname }}</span>
      <div class="chips">
        <button
          v-for="t in items"
          :key="t"
          type="button"
          class="chip tiny qchip"
          :class="{ on: has(t) }"
          :disabled="disabled"
          @click="toggle(t)"
        >
          {{ t }}
        </button>
      </div>
    </div>
    <div v-show="customTerms.length" class="quick-group">
      <span class="quick-label">自定义</span>
      <div class="chips">
        <button
          v-for="t in customTerms"
          :key="t"
          type="button"
          class="chip tiny qchip custom"
          :class="{ on: has(t) }"
          :disabled="disabled"
          @click="toggle(t)"
        >
          {{ t }}
        </button>
      </div>
    </div>
    <div class="quick-add">
      <span class="quick-label">{{ lb[1] }}</span>
      <input
        v-model="draft"
        class="inp"
        type="text"
        :placeholder="lb[0]"
        autocomplete="off"
        :aria-label="lb[1]"
        :disabled="disabled"
        @keydown.enter.prevent="add"
      />
      <button type="button" class="btn sm" :disabled="disabled" @click="add">＋ 追加</button>
    </div>
  </details>
</template>

<style scoped>
.chips {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
}
.chip {
  border: 1px solid var(--border);
  background: var(--bg);
  color: var(--text-2);
  border-radius: 999px;
  padding: 5px 10px;
  min-height: 30px;
  font-size: 12px;
  line-height: 1.2;
  cursor: pointer;
  font-family: inherit;
}
.chip:hover {
  border-color: var(--accent);
  color: var(--text);
}
.chip.on {
  background: var(--accent);
  border-color: var(--accent);
  color: #fff;
  font-weight: 600;
}
.chip:disabled {
  cursor: default;
  opacity: 0.75;
}
.chip.tiny {
  padding: 4px 9px;
  min-height: 26px;
  font-size: 11px;
}
.quick {
  margin-top: 2px;
}
.quick > summary {
  font-size: 11px;
  color: var(--accent);
  cursor: pointer;
  list-style: none;
  user-select: none;
}
.quick > summary::-webkit-details-marker {
  display: none;
}
.quick > summary::before {
  content: '\25b8 ';
}
.quick[open] > summary::before {
  content: '\25be ';
}
.quick-group {
  display: flex;
  flex-direction: column;
  gap: 4px;
  margin-top: 5px;
}
.quick-label {
  font-size: 10.5px;
  color: var(--text-2);
}
.quick-add {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-top: 7px;
}
.quick-add .quick-label {
  flex: none;
  font-size: 10.5px;
  color: var(--text-2);
}
.quick-add .inp {
  flex: 1;
  min-width: 0;
  border: 1px solid var(--border);
  border-radius: 6px;
  background: var(--bg);
  color: var(--text);
  padding: 4px 8px;
  min-height: 30px;
  font-size: 12px;
  outline: none;
  font-family: inherit;
}
.quick-add .inp:focus {
  border-color: var(--accent);
}
.quick-add .btn {
  flex: none;
  min-height: 30px;
  padding: 3px 9px;
  font-size: 11.5px;
}
.qchip.custom {
  border-style: dashed;
  background: var(--bg-2);
}
.qchip.custom.on {
  border-style: solid;
  background: var(--accent);
  border-color: var(--accent);
  color: #fff;
}
</style>
