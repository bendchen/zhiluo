<script setup lang="ts">
/**
 * 历史版本（§8.3 / §11 / §5.8 K1）：列出这篇在云端的**内容历史**，可按版本预览与恢复。
 *
 * 口径提醒（别在这里"顺手加功能"）：
 * - 历史只存在于云端，本地不缓存列表 ⇒ 每次打开都要联网；
 * - 对象存储引擎（V3）没有 `versions/` 对象层：**历史 = 日志里的 rev 组**，
 *   每一版对应一个不可变 tree 对象。列表项 = `rev` + 该版 tree id；
 *   文件表要选中那一版之后才去取它的 tree；
 * - 恢复走正常提交序（`restore_version`）：先与云端对齐 → 要求本端没有未提交改动 →
 *   预检对象齐全才动手 → 旧目录备份进 `_trash/restore/...`，恢复后该篇置脏、下次同步上行。
 *   所以**恢复不是"撤销"**：它会以新的一次提交（新 rev）把历史内容重新发布出去。
 *   标题/位置/标签**不还原**（只还原内容）。
 */
import { computed, ref } from 'vue'
import { confirmDialog } from '../dialog'
import {
  api,
  formatSize,
  writeErrorText,
  type HistoryEntry,
  type VersionRecord,
  type RestoreReport,
} from '../api'

const props = defineProps<{
  guid: string
  title: string
  /** 当前内容摘要（清单 `exported_md5`）；用来本地标出"当前版本"，省一次 GET */
  currentDigest?: string
}>()

const emit = defineEmits<{
  (e: 'close'): void
  /** 恢复已提交（App 据此刷新目录树/列表/阅读区） */
  (e: 'restored', rep: RestoreReport): void
}>()

const items = ref<HistoryEntry[]>([])
const loading = ref(false)
const error = ref('')
const selected = ref<number | null>(null)
const record = ref<VersionRecord | null>(null)
const recordBusy = ref(false)
const busy = ref('')
const preview = ref<RestoreReport | null>(null)
const msg = ref('')

load()

async function load() {
  loading.value = true
  error.value = ''
  try {
    items.value = await api.listHistory(props.guid)
    // 默认选中第一条"非当前"的版本（当前版本恢复没意义）
    const first = items.value.find((h) => !isCurrent(h)) ?? items.value[0]
    if (first) await pick(first)
  } catch (e) {
    error.value = writeErrorText(e)
  } finally {
    loading.value = false
  }
}

function isCurrent(h: HistoryEntry) {
  if (h.is_current) return true
  return !!props.currentDigest && h.digest === props.currentDigest
}

/** 服务端 `LastModified` 是 RFC2822；解析不了就原样显示（不假装成时间） */
function fmtTime(s: string | null): string {
  if (!s) return '—'
  const d = new Date(s)
  return Number.isNaN(d.getTime()) ? s : d.toLocaleString()
}

async function pick(h: HistoryEntry) {
  if (recordBusy.value) return
  selected.value = h.revision
  record.value = null
  preview.value = null
  msg.value = ''
  recordBusy.value = true
  try {
    record.value = await api.readHistory(props.guid, h.revision)
  } catch (e) {
    // 单条读失败不影响列表：把原因摆出来，用户可换一条
    msg.value = writeErrorText(e)
  } finally {
    recordBusy.value = false
  }
}

const selectedEntry = computed(
  () => items.value.find((h) => h.revision === selected.value) ?? null
)
/** 选中的就是当前版本 ⇒ 恢复无意义，按钮置灰（真点了后端也会报 `already_current`） */
const selIsCurrent = computed(() => !!selectedEntry.value && isCurrent(selectedEntry.value))

/**
 * 恢复。`dryRun=true` 只预检（能否恢复、要下多少字节）——不碰磁盘也不写清单，
 * 所以"先预检再确认"是零成本的；真正恢复前再问一句（会覆盖当前内容，但旧内容进备份）。
 */
async function restore(dryRun: boolean) {
  const h = selectedEntry.value
  if (!h) return
  if (!dryRun) {
    const ok = await confirmDialog(
      `确定把「${props.title}」恢复到提交 ${h.revision}（${fmtTime(h.last_modified)}）的版本？\n\n` +
        `当前内容会先备份到 _trash/restore/…，恢复后这一篇会被标记为待上传（下次同步以新提交发布）。`
    )
    if (!ok) return
  }
  busy.value = dryRun ? 'dry' : 'restore'
  msg.value = ''
  try {
    const rep = await api.restoreVersion(props.guid, h.revision, dryRun)
    if (dryRun) {
      preview.value = rep
      msg.value = rep.already_current
        ? '当前内容与该版本一致：无需恢复。'
        : `预检通过：共 ${rep.files_total} 个文件，需写入 ${rep.files_write} 个（${formatSize(
            rep.bytes_write
          )}），可直接复用 ${rep.files_reuse} 个。`
    } else {
      preview.value = rep
      msg.value = rep.already_current
        ? '当前内容与该版本一致：未做任何改动。'
        : `已恢复：写入 ${rep.files_write} 个文件（${formatSize(rep.bytes_write)}），复用 ${
            rep.files_reuse
          } 个${rep.backup_rel ? `；旧内容已备份到 ${rep.backup_rel}` : ''}。`
      if (rep.committed) emit('restored', rep)
    }
    if (rep.warnings.length) msg.value += `\n告警：${rep.warnings.join('；')}`
  } catch (e) {
    msg.value = writeErrorText(e)
  } finally {
    busy.value = ''
  }
}
</script>

<template>
  <div class="modal-mask" @click.self="emit('close')">
    <div class="modal modal-history">
      <div class="modal-head">
        <span class="title">🕘 历史版本 · {{ title }}</span>
        <span class="grow"></span>
        <button :disabled="loading" @click="load">刷新</button>
        <button @click="emit('close')">关闭</button>
      </div>
      <div class="modal-body hist-body">
        <div v-if="error" class="empty-hint">{{ error }}</div>
        <div v-else-if="loading" class="empty-hint">正在列出云端历史…</div>
        <div v-else-if="!items.length" class="empty-hint">
          这篇还没有历史版本<br /><br />
          <span style="font-size: 12px">
            只有「内容」提交才会留下版本（仅改名/移动/改标签不产生历史）；更早的日志段被合并云端历史
            或清理云端冗余折叠后，就不再出现在这里。
          </span>
        </div>
        <template v-else>
          <div class="hist-list">
            <div
              v-for="h in items"
              :key="h.revision"
              class="hist-row"
              :class="{ active: h.revision === selected }"
              @click="pick(h)"
            >
              <span class="hist-rev">#{{ h.revision }}</span>
              <span class="hist-time">{{ fmtTime(h.last_modified) }}</span>
              <span class="hist-size">{{ formatSize(h.bytes) }}</span>
              <span v-if="isCurrent(h)" class="hist-cur">当前</span>
            </div>
          </div>
          <div class="hist-detail">
            <div v-if="recordBusy" class="empty-hint">读取版本记录…</div>
            <template v-else-if="record">
              <div class="hist-meta">
                <span>提交号 #{{ record.manifest_revision }}</span>
                <span>提交时间 {{ record.committed_at || '—' }}</span>
                <span>文件 {{ record.files.length }} 个</span>
                <span
                  >合计 {{ formatSize(record.files.reduce((s, f) => s + f.size, 0)) }}</span
                >
                <span class="hist-digest" :title="record.digest">{{ record.digest.slice(0, 12) }}…</span>
              </div>
              <div class="hist-files">
                <div v-for="f in record.files" :key="f.rel_path" class="hist-file">
                  <span :class="{ body: f.is_body }">{{ f.rel_path }}</span>
                  <span class="hist-size">{{ formatSize(f.size) }}</span>
                </div>
              </div>
            </template>
            <div v-else class="empty-hint">选一条版本查看它的文件表</div>
          </div>
          <div class="hist-actions">
            <button :disabled="!!busy || !record || selIsCurrent" @click="restore(true)">
              {{ busy === 'dry' ? '预检中…' : '预检（不写盘）' }}
            </button>
            <button
              class="primary"
              :disabled="!!busy || !record || selIsCurrent"
              @click="restore(false)"
            >
              {{ busy === 'restore' ? '恢复中…' : '恢复到此版本' }}
            </button>
            <span class="grow"></span>
            <span v-if="preview?.already_current" class="hist-hint">与当前一致</span>
          </div>
          <pre v-if="msg" class="hist-msg">{{ msg }}</pre>
        </template>
      </div>
    </div>
  </div>
</template>

<style scoped>
.modal-history {
  width: min(860px, 92vw);
  height: min(620px, 86vh);
}
.hist-body {
  display: flex;
  flex-direction: column;
  min-height: 0;
  gap: 8px;
}
.hist-list {
  max-height: 40%;
  overflow: auto;
  border: 1px solid var(--line, rgba(128, 128, 128, 0.25));
  border-radius: 6px;
}
.hist-row {
  display: flex;
  gap: 12px;
  align-items: center;
  padding: 6px 10px;
  font-size: 12px;
  cursor: pointer;
  border-bottom: 1px solid var(--line, rgba(128, 128, 128, 0.15));
}
.hist-row:last-child {
  border-bottom: none;
}
.hist-row:hover {
  background: rgba(128, 128, 128, 0.1);
}
.hist-row.active {
  background: rgba(90, 150, 255, 0.16);
}
.hist-rev {
  font-variant-numeric: tabular-nums;
  min-width: 82px;
}
.hist-time {
  flex: 1;
  color: var(--text-2);
}
.hist-size {
  color: var(--text-2);
  font-variant-numeric: tabular-nums;
}
.hist-cur {
  font-size: 11px;
  padding: 0 6px;
  border-radius: 999px;
  background: rgba(60, 170, 90, 0.18);
  color: var(--text-2);
}
.hist-detail {
  flex: 1;
  min-height: 0;
  overflow: auto;
  border: 1px solid var(--line, rgba(128, 128, 128, 0.25));
  border-radius: 6px;
  padding: 8px 10px;
}
.hist-meta {
  display: flex;
  flex-wrap: wrap;
  gap: 12px;
  font-size: 12px;
  color: var(--text-2);
  margin-bottom: 6px;
}
.hist-digest {
  font-family: ui-monospace, monospace;
}
.hist-file {
  display: flex;
  gap: 10px;
  font-size: 12px;
  padding: 2px 0;
  font-family: ui-monospace, monospace;
}
.hist-file .body {
  font-weight: 600;
}
.hist-file .hist-size {
  margin-left: auto;
}
.hist-actions {
  display: flex;
  gap: 8px;
  align-items: center;
}
.hist-hint {
  font-size: 12px;
  color: var(--text-2);
}
.hist-msg {
  margin: 0;
  max-height: 120px;
  overflow: auto;
  font-size: 12px;
  white-space: pre-wrap;
  background: rgba(128, 128, 128, 0.1);
  border-radius: 6px;
  padding: 8px 10px;
}
</style>
