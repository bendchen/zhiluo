<script setup lang="ts">
// 选项组：单选（点第二次取消）或多选数组。
//
// 为什么要做成组件：整张表单有 12 组 chip（诱因/性质/病性/治则/配穴法/手法/得气/灸感/其他疗法/
// 医嘱/禁忌/反应类型），每组都是「遍历 + 判选中 + 点一下切一个」，抄 12 遍必出错。
//
// `options` 兼容两种形状：`string[]`（普通选项）与 `[值, 副标][]`（`QUALITIES` 的「胀痛 · 气滞」）。
// `dots` 给经脉 chip 上色（颜色取自六经而非选项自身）。
import { computed, ref } from 'vue'
type Opt = string | readonly [string, string]

const props = defineProps<{
  options: ReadonlyArray<Opt>
  /** 单选传字符串，多选传数组 */
  modelValue: string | string[]
  single?: boolean
  /** 暖色（用于「病性」「性质」这类辨证色） */
  warm?: boolean
  /** 选项 → 圆点颜色 */
  dots?: Record<string, string>
  /** 选项值 → 显示文字（经脉 chip 要显示「肺经」而不是 `LU`） */
  labels?: Record<string, string>
  /** 分组标题 → 选项值列表；给了就按组排版（经脉 chip 用） */
  groups?: ReadonlyArray<readonly [string, readonly string[]]>
  /** 只读（历史诊次预览）：全部 chip 禁用、不可切换 */
  disabled?: boolean
  /**
   * 「无 / 阴性」互斥选项（多选专用，如禁忌筛查「以上均无」、过敏史「否认过敏」）：
   * 勾它清空同组其余项；勾其余项自动取消它。单选模式忽略。
   */
  none?: string
  /** 选项多时显示筛选框（按显示文字/值子串过滤；已选项始终保留可见，便于取消） */
  search?: boolean
}>()

const emit = defineEmits<{ (e: 'update:modelValue', v: string | string[]): void }>()

const valOf = (o: Opt) => (Array.isArray(o) ? o[0] : (o as string))
const labelOf = (o: Opt) => {
  const v = valOf(o)
  if (props.labels && props.labels[v]) return props.labels[v]
  return Array.isArray(o) ? (o[1] ? `${o[0]} · ${o[1]}` : o[0]) : (o as string)
}

const on = (v: string) =>
  props.single ? props.modelValue === v : (props.modelValue as string[]).includes(v)

function pick(v: string) {
  if (props.disabled) return
  if (props.single) {
    emit('update:modelValue', props.modelValue === v ? '' : v)
    return
  }
  const arr = props.modelValue as string[]
  // 「无」互斥：勾 none ⇒ 清空其余只留它；勾其余 ⇒ 取消 none
  if (props.none && v === props.none) {
    const on = !arr.includes(v)
    emit('update:modelValue', on ? [v] : [])
    return
  }
  if (props.none && !arr.includes(v)) {
    emit('update:modelValue', [...arr.filter((x) => x !== props.none!), v])
    return
  }
  emit('update:modelValue', arr.includes(v) ? arr.filter((x) => x !== v) : [...arr, v])
}

/** 分组渲染时的选项表（组内按 groups 给的 id 顺序，未知 id 也照常显示） */
const grouped = () => props.groups ?? []

/* ---------------- 筛选（search） ---------------- */
const q = ref('')
const normQ = computed(() => q.value.trim().toLowerCase())
function hit(o: Opt | string): boolean {
  const s = normQ.value
  if (!s) return true
  const label = labelOf(o as Opt).toLowerCase()
  const val = String(valOf(o as Opt)).toLowerCase()
  return label.includes(s) || val.includes(s)
}
/** 已选项始终保留可见：否则筛掉后无法看到/取消已选中的项 */
function shown(o: Opt | string): boolean {
  return !props.search || hit(o) || on(valOf(o as Opt))
}
const shownOptions = computed(() => props.options.filter((o) => shown(o)))
function shownIds(ids: readonly string[]): string[] {
  return props.search ? ids.filter((id) => shown(id)) : ids.slice()
}
</script>

<template>
  <div class="chips" :class="{ warm }">
    <input
      v-if="search"
      v-model="q"
      class="chipq"
      type="text"
      placeholder="筛选…"
      :disabled="disabled"
    />
    <template v-if="groups && groups.length">
      <div v-for="[gname, ids] in grouped()" :key="gname" class="grow">
        <span class="gname">{{ gname }}</span>
        <button
          v-for="id in shownIds(ids)"
          :key="id"
          type="button"
          class="chip"
          :class="{ on: on(id) }"
          :style="dots && dots[id] ? { '--dot': dots[id] } : undefined"
          :disabled="disabled"
          @click="pick(id)"
        >
          <i v-if="dots && dots[id]" class="dot" />
          {{ labelOf(id) }}
        </button>
      </div>
    </template>
    <template v-else>
      <button
        v-for="o in shownOptions"
        :key="valOf(o)"
        type="button"
        class="chip"
        :class="{ on: on(valOf(o)) }"
        :disabled="disabled"
        @click="pick(valOf(o))"
      >
        {{ labelOf(o) }}
      </button>
    </template>
  </div>
</template>

<style scoped>
.chips {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}
.chipq {
  flex: 1 0 100%;
  width: 100%;
  box-sizing: border-box;
  border: 1px dashed var(--border);
  border-radius: 6px;
  background: var(--bg);
  color: var(--text);
  font-size: 11.5px;
  padding: 3px 8px;
  outline: none;
}
.chipq:focus {
  border-style: solid;
  border-color: var(--accent);
}
.chipq::placeholder {
  color: var(--text-2);
  opacity: 0.7;
}
.grow {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
  margin: 3px 0;
}
.gname {
  font-size: 10.5px;
  color: var(--text-2);
  width: 42px;
  flex: none;
  opacity: 0.8;
}
.chip {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 3px 9px;
  font-size: 12px;
  border-radius: 999px;
  border: 1px solid var(--border);
  background: var(--bg);
  color: var(--text-2);
  cursor: pointer;
  transition: background 0.12s, color 0.12s, border-color 0.12s;
  white-space: nowrap;
}
.chip:hover {
  border-color: var(--accent);
  color: var(--text);
}
.chip.on {
  background: var(--accent);
  border-color: var(--accent);
  color: #fff;
}
.chip:disabled {
  cursor: default;
  opacity: 0.75;
}
.chip .dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--dot, var(--accent));
  flex: none;
}
.chip.on .dot {
  background: #fff;
}
/* 辨证色：病性/性质选中用暖色，和普通选项区分开（这组值会进医案正文的病性一行） */
.warm .chip.on {
  background: #b4651f;
  border-color: #b4651f;
}
</style>
