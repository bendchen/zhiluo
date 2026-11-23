/**
 * **应用内模态对话框**（P0）—— 用来替代 `window.confirm` / `window.alert`。
 *
 * ## 为什么不能用原生 JS 对话框
 *
 * 本项目的窗口是 Tauri 2（wry + WKWebView）。**tauri 2.11.5 / tauri-runtime-wry /
 * wry 0.55.1 都没有实现 WKUIDelegate 的 JS 对话框方法**
 * （`runJavaScriptConfirmPanelWithMessage:` / `runJavaScriptAlertPanelWithMessage:` …）：
 *
 * - `window.alert()` ⇒ **什么都不弹**，用户永远看不到错误信息；
 * - `window.confirm()` ⇒ **不弹窗、且直接返回 `true`**（2026-11-18 真机实测）。
 *
 * 后果不是「少个确认框」而是**数据丢失**：设置页「探测并同步」遇到 `kind=pair` 时，
 * 产品裁定要求先弹「本地会清空，以云存储上内容为准」，但用户根本看不到 ——
 * 点一下就把本地库清进回收站、并把笔记墓碑化上行。
 *
 * `NoteDialog.vue` 里「`confirm()` 可用」那句注释是**错的**，别据此回退。
 *
 * ## 用法
 *
 * ```ts
 * if (!(await confirmDialog('立即清理保留期已过的回收站项？此操作不可撤销。'))) return
 * await alertDialog({ title: '导出失败', message: String(e) })
 * ```
 *
 * 界面由 `DialogHost.vue` 渲染（挂在 `App.vue` 根部，覆盖整窗）。
 * 调用方必须 `await` —— 本模块是异步的，这正是不能继续用原生 `confirm()` 的地方。
 */
import { ref } from 'vue'

export type DialogKind = 'confirm' | 'alert'

export interface DialogRequest {
  kind: DialogKind
  title: string
  message: string
  /** 确认按钮文案 */
  confirmText: string
  /** 取消按钮文案（`alert` 不用） */
  cancelText: string
  /** 确认按钮走危险色（不可逆操作） */
  danger: boolean
  /** 内部：`settle()` 用来兑现 Promise */
  resolve: (ok: boolean) => void
}

/** 当前正在显示的对话框（`null` = 无） */
export const activeDialog = ref<DialogRequest | null>(null)

/** 兑现并关闭当前对话框 */
export function resolveDialog(ok: boolean): void {
  const d = activeDialog.value
  activeDialog.value = null
  d?.resolve(ok)
}

function mount(req: DialogRequest): void {
  // 前一个还没兑现就被顶掉 ⇒ 先按「取消」兑现，绝不让调用方的 await 永远挂住
  // （挂住的后果比弹错框严重：整个操作卡在半途，连 finally 都不跑）
  if (activeDialog.value) {
    const prev = activeDialog.value
    activeDialog.value = null
    prev.resolve(false)
  }
  activeDialog.value = req
}

export interface ConfirmOptions {
  title?: string
  message: string
  confirmText?: string
  cancelText?: string
  /** 默认 `true` —— 用它的地方基本都是不可逆操作 */
  danger?: boolean
}

/**
 * 替代 `window.confirm()`：**真的会弹窗**，取消返回 `false`。
 */
export function confirmDialog(opts: ConfirmOptions | string): Promise<boolean> {
  const o = typeof opts === 'string' ? { message: opts } : opts
  return new Promise<boolean>((resolve) => {
    mount({
      kind: 'confirm',
      title: o.title ?? '请确认',
      message: o.message,
      confirmText: o.confirmText ?? '确定',
      cancelText: o.cancelText ?? '取消',
      danger: o.danger ?? true,
      resolve,
    })
  })
}

export interface AlertOptions {
  title?: string
  message: string
  okText?: string
}

/**
 * 替代 `window.alert()`：**真的会弹窗**（原生 `alert()` 在本项目里是静默 no-op）。
 */
export function alertDialog(opts: AlertOptions | string): Promise<void> {
  const o = typeof opts === 'string' ? { message: opts } : opts
  return new Promise<void>((resolve) => {
    mount({
      kind: 'alert',
      title: o.title ?? '提示',
      message: o.message,
      confirmText: o.okText ?? '知道了',
      cancelText: '',
      danger: false,
      resolve: () => resolve(),
    })
  })
}
