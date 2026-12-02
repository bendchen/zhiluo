// 病例的「打印 / 导出」——只做 DOM 与文件落地，**文本一律取自 `src/case/`**
// （纯逻辑层不许出现 DOM；反过来，DOM 层也不许自己拼节结构，否则打印出来的
// 节名/标签会和界面、和 `note.md` 三处不一致）。
//
// ## 打印为什么不用 iframe
//
// iframe 打印在 WKWebView 里有两个坑：① `contentWindow.print()` 可能被拦，
// ② 打印时 iframe 的样式表要重新加载，容易打出裸文本。
// 这里改成「页面上挂一个隐藏的打印容器 + `@media print` 只显示它」：
// 样式直接吃当前文档，交给系统打印的就是用户眼前这份渲染。
// 真正按下打印键的是后端（`print_window_cmd`），原因见 `printCase()` 的注释。
//
// 打印容器里的内容是**每次打印重新生成**的，`#print-root` 恒为空置状态，
// 不会把上一份病例的残影带出来。

import { composeSections, findingLine, rxLine } from './case/text.ts'
import { blankCase, type CaseDoc } from './case/types.ts'

const PRINT_ROOT_ID = 'print-root'

/** HTML 转义（正文可能含 `<`/`&`，直接拼会把打印页结构搞坏） */
function esc(s: string): string {
  return s
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
}

/**
 * 医案 → 打印用 HTML 片段（不含 `<html>` 外壳）。
 *
 * 三条规矩，与 `caseMarkdown()` 同口径（别改）：
 *
 * 1. **节结构走 `composeSections()`** —— 与界面预览、`note.md` 完全同源；
 * 2. **没被填过的节整节不打印**，判据是「与 `blankCase()` 的同一字段逐字比」：
 *    `体位=仰卧位`、`留针20分钟`、`频次=隔日1次` 这些默认值不许把空白病例撑成
 *    一份"做过治疗"的记录 —— 打印件是给病人/病历看的**成稿**，写上去就等于宣称做过。
 *    但一节里只要有一个字段被改过，**整节连默认值一起打印**（否则成半截记录）；
 * 3. **空值行跳过**：打印件不留一整排只有标签的空行。
 *
 * 处方与察经用的是 `rxLine()` / `findingLine()`，与纯文本导出**一字不差** ——
 * 同一份病例"打印出来的"和"复制出来的"必须是同一个东西。
 */
export function casePrintHtml(d: CaseDoc, guid?: string | null): string {
  const head = `<header class="pc-head">
    <h1>针灸医案（经络辨证）</h1>
    <p class="pc-sub">定位 · 归经 · 察经 · 辨经 · 立法 · 选穴 · 施术 · 验效</p>
  </header>`

  const mine = composeSections(d)
  const blank = composeSections(blankCase())

  const body = mine
    .map((s, i) => {
      const bmap = new Map(blank[i].lines)
      // 这一节有没有被真正填过（任一字段值 ≠ 默认值，且非空）
      const touched = s.lines.some(([k, v]) => v.trim() && v !== (bmap.get(k) ?? ''))
      const listRows: string[] = []
      if (s.custom === 'findings') {
        for (let j = 0; j < d.exam.findings.length; j++) listRows.push(findingLine(d, j))
      } else if (s.custom === 'rx') {
        for (let j = 0; j < d.rx.points.length; j++) listRows.push(rxLine(d, j))
      }
      if (!touched && !listRows.length) return ''

      const rows = s.lines
        .filter(([, v]) => v && v.trim())
        .map(([k, v]) => `<div class="pc-row"><b>${esc(k)}</b><span>${esc(v)}</span></div>`)
        .join('')
      const list = listRows
        .map((t) => `<div class="pc-row pc-li"><span>${esc(t.trim())}</span></div>`)
        .join('')
      const warn = s.warn ? ' pc-warn' : ''
      return `<section class="pc-sec${warn}"><h2>${esc(s.no)} · ${esc(s.t)}</h2>${rows}${list}</section>`
    })
    .filter(Boolean)
    .join('')

  // 页脚落款：引文只出现在打印层（另一处在图谱栏 MeridianMap.vue），是**固定装饰**，
  // 与病例数据无关 —— 绝不进 caseMarkdown()/caseText()（逐字一致契约），也不随病例增删。
  const foot = `<footer class="pc-foot"><div>记录日期：${esc(d.meta.date)}${
    d.meta.doctor ? `　医师签名：${esc(d.meta.doctor)}` : ''
  }</div><div class="pc-foot-quote">经脉者，所以能决死生，处百病，调虚实，不可不通。—— 《灵枢·经脉》</div></footer>`
  // 附图：只有拿到 guid 才拼得出发图片地址（`wiznote://` 宿主协议）。
  // 未建篇时宁可不印，也不印一排破图 —— 图在包外没有任何可打印的来源。
  const figs =
    d.photos.length && guid
      ? `<section class="pc-sec pc-figs-sec"><h2>附 · 图片</h2><div class="pc-figs">${d.photos
          .map(
            (p) =>
              `<figure class="pc-fig"><img src="${esc(`wiznote://${guid}/${p.entry}`)}" alt="${esc(
                p.caption,
              )}" />${p.caption ? `<figcaption>${esc(p.caption)}</figcaption>` : ''}</figure>`,
          )
          .join('')}</div></section>`
      : ''
  return `${head}${body}${figs}${foot}`
}

/**
 * 等打印容器里的图片解码完再调 `print()`。
 *
 * 附图走 `wiznote://` 协议，是异步读包：`innerHTML` 之后只等一帧，图往往还没到，
 * 打出来就是一排空白框。这里等到 `load`/`error`，最多等 1.2s —— 坏图也要放行，
 * 不能让一张读不到的小图把打印卡死。
 */
async function waitImages(root: HTMLElement, ms = 1200): Promise<void> {
  const imgs = [...root.querySelectorAll<HTMLImageElement>('img')].filter((i) => !i.complete)
  if (!imgs.length) return
  await Promise.race([
    Promise.all(
      imgs.map(
        (i) =>
          new Promise<void>((resolve) => {
            i.addEventListener('load', () => resolve(), { once: true })
            i.addEventListener('error', () => resolve(), { once: true })
          }),
      ),
    ),
    new Promise<void>((resolve) => setTimeout(resolve, ms)),
  ])
}

/** 拿（必要时建）隐藏的打印容器 */
function printRoot(): HTMLElement {
  let el = document.getElementById(PRINT_ROOT_ID)
  if (!el) {
    el = document.createElement('div')
    el.id = PRINT_ROOT_ID
    document.body.appendChild(el)
  }
  return el
}

/** 打印容器里那份 HTML 的清理句柄（屏上是 `display:none`，留着不碍事，只是别一直挂着旧的） */
let printAfter: (() => void) | null = null
let printTimer = 0
let printSeq = 0

/**
 * 打印完之后再清 `#print-root`。
 *
 * **不能**在 `doPrint()` 返回后立刻清：macOS 的打印面板是异步 modal，`print()` 立刻
 * 返回、WebKit 之后才渲染打印页 —— 清早了打出来是空白（实测过一次：预览里成了整个
 * 应用界面，因为连临时的 `body.printing` 都被摘掉了，见 `style.css` 的注释）。
 *
 * 正常路径等 `afterprint`（面板一关 WebKit 就发，再留 1.5s 让渲染落定）；
 * WKWebView 不保证发，所以另挂一个 10 分钟兜底 —— 期间容器在屏幕上不可见，
 * 代价只是内存里挂着一份 HTML。
 */
function schedulePrintCleanup(root: HTMLElement) {
  if (printAfter) window.removeEventListener('afterprint', printAfter)
  window.clearTimeout(printTimer)
  const seq = ++printSeq
  const done = () => {
    if (printAfter === done) {
      window.removeEventListener('afterprint', done)
      printAfter = null
      window.clearTimeout(printTimer)
    }
    // 1500ms 之后再清：`afterprint` 有可能比渲染还早（WKWebView 不保证顺序），
    // 立刻清会把刚填好的打印页清成空白。这期间若又发起了一次打印（seq 变了）就不许清。
    window.setTimeout(() => {
      if (seq === printSeq) root.innerHTML = ''
    }, 1500)
  }
  printAfter = done
  window.addEventListener('afterprint', done)
  printTimer = window.setTimeout(done, 600_000)
}

/**
 * 打印当前病例。返回 `'ok'` / `'fallback'` / `'no-print'`。
 *
 * ## 为什么 `doPrint` 是注入的
 *
 * 主路径是**后端 IPC**（`tauri` 的 `WebviewWindow::print()` → wry 的
 * `printOperationWithPrintInfo:`）。`window.print()` 在本项目的 WKWebView 里
 * **存在但静默无效**：`typeof window.print === 'function'`，点了不报错、不弹窗、
 * 什么都不会发生（2026-11-13 真机实测）—— 所以不能拿它当主路径，也用不了
 * "没有 print 就降级"那套判断。
 *
 * 注入而不是直接 import `api`：这一层只管 DOM（`src/case/` 那边连 DOM 都不许有），
 * 谁去按打印键由调用方决定。`doPrint` 失败时才退回 `window.print()`
 * —— 那是给"在普通浏览器里跑"留的路，不是给桌面端留的。
 *
 * 不在这里判断"用户到底打没打"—— 打印对话框取消与成功都无法从 JS 观察，
 * 假装能判断只会写出骗人的提示。
 */
export async function printCase(
  d: CaseDoc,
  doPrint: () => Promise<unknown> = async () => window.print(),
  guid?: string | null,
): Promise<'ok' | 'fallback' | 'no-print'> {
  const root = printRoot()
  root.innerHTML = casePrintHtml(d, guid)
  try {
    // 附图要等图片真的到齐；没有图时是一步空跑
    await waitImages(root)
    // 等一帧：让新内容先落到布局上再调 print
    await new Promise<void>((r) => requestAnimationFrame(() => r()))
    try {
      await doPrint()
      // 打印页是异步渲染的 ⇒ 内容必须留到面板关掉之后
      schedulePrintCleanup(root)
      return 'ok'
    } catch (e) {
      // 后端这条路塌了：说清楚，别默默假装打了
      if (typeof window.print !== 'function') {
        console.error('[case] 打印失败（且 window.print 不可用）：', e)
        root.innerHTML = ''
        return 'no-print'
      }
      console.error('[case] 后端打印失败，退回 window.print（WKWebView 下通常无声无效）：', e)
      window.print()
      schedulePrintCleanup(root)
      return 'fallback'
    }
  } catch (e) {
    root.innerHTML = ''
    throw e
  }
}

/**
 * 用 `<a download>` 落一个文本文件。返回 `false` 表示这次下载**没能发起**
 * （`createObjectURL` 不可用之类）—— 调用方据此降级到"复制到剪贴板"。
 *
 * 注意：返回值只代表"下载被触发"，不代表文件真的写进了下载目录。
 * 浏览器不给网页这个信息，所以我们不编一个"已保存到 xxx"。
 */
export function downloadText(text: string, filename: string, mime = 'text/plain'): boolean {
  try {
    if (typeof URL.createObjectURL !== 'function') return false
    const blob = new Blob([text], { type: `${mime};charset=utf-8` })
    const url = URL.createObjectURL(blob)
    const a = document.createElement('a')
    a.href = url
    a.download = filename
    a.style.display = 'none'
    document.body.appendChild(a)
    a.click()
    // 立刻 revoke 会让部分 WebKit 版本取不到内容；给一个宏任务的时间窗
    setTimeout(() => {
      document.body.removeChild(a)
      URL.revokeObjectURL(url)
    }, 1000)
    return true
  } catch {
    return false
  }
}
