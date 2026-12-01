<script setup lang="ts">
/**
 * **应用内对话框的宿主**（配合 `src/dialog.ts`）。
 *
 * 挂在 `App.vue` 根部，渲染 `confirmDialog()` / `alertDialog()` 的请求。
 * 样式与 `NoteDialog.vue` 同源（沿用 `--bg/--border/--text` 变量），
 * 但 `z-index` 更高：它可能由设置页里的操作触发，不能被其它弹窗压住。
 */
import { computed, onBeforeUnmount, onMounted } from 'vue'
import { activeDialog, resolveDialog } from '../dialog'

const dlg = activeDialog

function ok() {
  resolveDialog(true)
}
function cancel() {
  // alert 只有一个按钮：Esc/返回键等于「知道了」
  resolveDialog(dlg.value?.kind === 'alert')
}

/** Enter = 确认，Esc = 取消（原生对话框的行为，用户会预期） */
function onKey(e: KeyboardEvent) {
  if (!dlg.value) return
  if (e.key === 'Escape') {
    e.preventDefault()
    cancel()
  } else if (e.key === 'Enter') {
    e.preventDefault()
    ok()
  }
}

onMounted(() => window.addEventListener('keydown', onKey))
onBeforeUnmount(() => window.removeEventListener('keydown', onKey))

const lines = computed(() => (dlg.value?.message ?? '').split('\n'))
</script>

<template>
  <div v-if="dlg" class="appdlg-backdrop" @click.self="cancel">
    <div class="appdlg" role="dialog" aria-modal="true">
      <div class="appdlg-title">{{ dlg.title }}</div>
      <div class="appdlg-msg">
        <p v-for="(line, i) in lines" :key="i" :class="{ blank: line.trim() === '' }">
          {{ line }}
        </p>
      </div>
      <div class="appdlg-actions">
        <button v-if="dlg.kind === 'confirm'" class="appdlg-btn" @click="cancel">
          {{ dlg.cancelText }}
        </button>
        <button
          class="appdlg-btn primary"
          :class="{ danger: dlg.danger }"
          autofocus
          @click="ok"
        >
          {{ dlg.confirmText }}
        </button>
      </div>
    </div>
  </div>
</template>

<style scoped>
.appdlg-backdrop {
  position: fixed;
  inset: 0;
  /* 必须高于所有模态层：`.modal-mask` 是 100（历史版本面板、删除确认都在用它），
     而「历史面板里点恢复 → 再弹一次确认」正是**模态之上再弹模态**。
     曾写 95（只压住 NoteDialog 的 70）⇒ 确认框被历史面板整块盖住：用户点「恢复到
     此版本」看起来毫无反应（2026-12-01 GUI 验收实测，F4）。 */
  z-index: 200;
  background: rgba(0, 0, 0, 0.38);
  display: flex;
  align-items: center;
  justify-content: center;
}
.appdlg {
  width: 470px;
  max-width: 90vw;
  max-height: 78vh;
  display: flex;
  flex-direction: column;
  gap: 12px;
  padding: 18px;
  background: var(--bg);
  border: 1px solid var(--border);
  border-radius: 10px;
  box-shadow: 0 12px 32px rgba(0, 0, 0, 0.28);
}
.appdlg-title {
  font-size: 15px;
  font-weight: 600;
  color: var(--text);
}
.appdlg-msg {
  overflow: auto;
  font-size: 13px;
  line-height: 1.6;
  color: var(--text-2);
  word-break: break-word;
}
.appdlg-msg p {
  margin: 0;
  white-space: pre-wrap;
}
.appdlg-msg p.blank {
  height: 6px;
}
.appdlg-actions {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
}
.appdlg-btn {
  padding: 6px 16px;
  border-radius: 6px;
  border: 1px solid var(--border);
  background: var(--bg);
  color: var(--text);
  font-size: 13px;
  cursor: pointer;
}
.appdlg-btn:hover {
  background: var(--bg-2);
}
.appdlg-btn.primary {
  background: #1677ff;
  border-color: #1677ff;
  color: #fff;
  font-weight: 600;
}
.appdlg-btn.primary.danger {
  background: var(--danger, #c0392b);
  border-color: var(--danger, #c0392b);
}
</style>
