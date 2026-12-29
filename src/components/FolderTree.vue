<script setup lang="ts">
import { ref, onMounted, watch } from 'vue'
import { api, type LibraryStats, type TreeNode } from '../api'
import TreeItem from './TreeItem.vue'

const props = defineProps<{
  selected: string
  /** 是否接受"拖笔记到此目录"（库上下文才接受） */
  droppable: boolean
}>()
const emit = defineEmits<{
  (e: 'select', path: string): void
  (e: 'drop-note', path: string): void
  (e: 'create-folder'): void
  (e: 'delete-folder', path: string): void
}>()

const tree = ref<TreeNode[]>([])
/**
 * 「全部笔记」角标 = 后端 `library_stats.visible_notes`（D-6）。
 *
 * 曾经在前端 Σ 顶层 `total_count`，而 `total_count` 派生自 `folder` 表 —— 库根笔记
 * （`location='/'`）切段后是空集、**不产生 folder 行**，于是永远不进 Σ（实测 5 篇显示 4）。
 * 现在数字只有一个来源，回收站排除也在后端同一个 WHERE 里（D-8）。
 */
const stats = ref<LibraryStats | null>(null)
const collapsed = ref<Set<string>>(new Set())
const loading = ref(true)

onMounted(load)

async function load() {
  loading.value = true
  try {
    // 统计失败不能让整棵树挂掉（未打开库 / 索引未建时 `library_stats` 会报错）：
    // 角标退回 0，目录树照常可用。
    const [t, st] = await Promise.all([
      api.getTree(),
      api.libraryStats().catch(() => null),
    ])
    tree.value = t
    stats.value = st
  } finally {
    loading.value = false
  }
}

function toggle(path: string) {
  const s = new Set(collapsed.value)
  if (s.has(path)) s.delete(path)
  else s.add(path)
  collapsed.value = s
}

// 「全部笔记」= 库根（location `/`）：拖到它等于移出所有目录
const rootOver = ref(false)
function onRootOver(e: DragEvent) {
  if (!props.droppable) return
  e.preventDefault()
  if (e.dataTransfer) e.dataTransfer.dropEffect = 'move'
  rootOver.value = true
}
function onRootDrop(e: DragEvent) {
  if (!props.droppable) return
  e.preventDefault()
  rootOver.value = false
  emit('drop-note', '/')
}

defineExpose({ load })

// 折叠状态持久化（FR-03.1）
const KEY = 'wizreader.folder_state'
watch(collapsed, (s) => localStorage.setItem(KEY, JSON.stringify([...s])), { deep: true })
onMounted(() => {
  try {
    const saved = localStorage.getItem(KEY)
    if (saved) collapsed.value = new Set(JSON.parse(saved))
  } catch {
    /* ignore */
  }
})
</script>

<template>
  <div class="panel panel-tree">
    <div class="panel-head">
      目录
      <span style="flex: 1"></span>
      <button
        v-if="droppable"
        class="mini-btn"
        title="在当前选中目录下新建目录"
        @click="emit('create-folder')"
      >
        ＋ 目录
      </button>
    </div>
    <div class="tree-scroll tree-node">
      <div v-if="loading" class="empty-hint">加载中…</div>
      <template v-else>
        <!-- 顶层"全部笔记"虚拟节点（FR-03.5）：拖到它就是移回库根 -->
        <div
          class="tree-row"
          :class="{ active: props.selected === '', 'drop-over': rootOver }"
          @click="emit('select', '')"
          @dragover="onRootOver"
          @dragleave="rootOver = false"
          @drop="onRootDrop"
        >
          <span class="tree-toggle"></span>
          <span>📚 全部笔记</span>
          <span class="cnt">{{ stats?.visible_notes ?? 0 }}</span>
        </div>
        <!-- 系统目录分组（P14） -->
        <div v-if="tree.some((n) => n.is_system)" class="tree-group-label">系统目录</div>
        <TreeItem
          v-for="node in tree.filter((n) => n.is_system)"
          :key="node.path"
          :node="node"
          :selected="props.selected"
          :collapsed="collapsed"
          :droppable="props.droppable"
          @select="(p) => emit('select', p)"
          @toggle="toggle"
          @drop-note="(p) => emit('drop-note', p)"
          @delete-folder="(p) => emit('delete-folder', p)"
        />
        <div class="tree-group-label">我的目录</div>
        <TreeItem
          v-for="node in tree.filter((n) => !n.is_system)"
          :key="node.path"
          :node="node"
          :selected="props.selected"
          :collapsed="collapsed"
          :droppable="props.droppable"
          @select="(p) => emit('select', p)"
          @toggle="toggle"
          @drop-note="(p) => emit('drop-note', p)"
          @delete-folder="(p) => emit('delete-folder', p)"
        />
      </template>
    </div>
  </div>
</template>

<style scoped>
.mini-btn {
  padding: 1px 8px;
  font-size: 11px;
  line-height: 1.6;
}
.tree-row.drop-over {
  background: rgba(22, 119, 255, 0.18);
  outline: 1px dashed #1677ff;
  outline-offset: -1px;
}
</style>


