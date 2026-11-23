/**
 * **P0 回归哨兵：源码里不得再出现原生 `alert` / `confirm` / `prompt`。**
 *
 * 为什么这条要当测试钉住：本项目的窗口是 Tauri 2（wry + WKWebView），
 * **tauri 2.11.5 / tauri-runtime-wry / wry 0.55.1 都没有实现 WKUIDelegate 的
 * JS 对话框方法**（`runJavaScriptConfirmPanelWithMessage:` 等）：
 *
 * - `window.alert()` ⇒ 什么都不弹（用户永远看不到错误）；
 * - `window.confirm()` ⇒ **不弹窗、直接返回 true**。
 *
 * 2026-11-18 真机实测：设置页「探测并同步」遇到 `kind=pair` 时，产品裁定要求先弹
 * 「本地会清空，以云存储上内容为准」，但 `confirm()` 静默返回 true ⇒ 用户没看到任何
 * 提示，本地 3 篇被清进回收站、云端多出 3 条 `op:del`。
 *
 * 结论：不可逆确认一律走 `src/dialog.ts` 的 `confirmDialog` / `alertDialog`
 * （应用内模态，由 `DialogHost.vue` 渲染）。这条测试就是防回退的。
 */
import { test } from 'node:test'
import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const SRC = path.join(path.dirname(fileURLToPath(import.meta.url)), '..', 'src')

/** 递归收集 `src/` 下的 .ts / .vue */
function walk(dir) {
  const out = []
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    const p = path.join(dir, e.name)
    if (e.isDirectory()) out.push(...walk(p))
    else if (/\.(ts|vue)$/.test(e.name)) out.push(p)
  }
  return out
}

/** 粗暴但够用的注释剥离：`<!-- -->`、`/* *\/`、`//` 到行尾 */
function stripComments(text) {
  return text
    .replace(/<!--[\s\S]*?-->/g, '')
    .replace(/\/\*[\s\S]*?\*\//g, '')
    .replace(/^\s*\/\/.*$/gm, '')
    .replace(/\/\/[^\n]*/g, '')
}

const NATIVE = /(?<![\w.$])(alert|confirm|prompt)\s*\(/

test('源码里不得出现原生 alert / confirm / prompt（WKWebView 里它们不弹窗）', () => {
  const offenders = []
  for (const f of walk(SRC)) {
    const raw = fs.readFileSync(f, 'utf8')
    const code = stripComments(raw)
    // 逐个匹配，带上行号方便定位
    code.split('\n').forEach((line, i) => {
      const m = line.match(NATIVE)
      if (m) offenders.push(`${path.relative(SRC, f)}:${i + 1}  ${m[1]}()  ${line.trim().slice(0, 80)}`)
    })
  }
  assert.deepEqual(
    offenders,
    [],
    '发现原生对话框调用 —— 请改用 src/dialog.ts 的 confirmDialog/alertDialog：\n' +
      offenders.join('\n')
  )
})

test('window.confirm / window.alert / window.prompt 一处都不许留', () => {
  const offenders = []
  for (const f of walk(SRC)) {
    const code = stripComments(fs.readFileSync(f, 'utf8'))
    code.split('\n').forEach((line, i) => {
      if (/window\.(alert|confirm|prompt)\s*\(/.test(line)) {
        offenders.push(`${path.relative(SRC, f)}:${i + 1}  ${line.trim().slice(0, 80)}`)
      }
    })
  }
  assert.deepEqual(offenders, [], offenders.join('\n'))
})
