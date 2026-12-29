/**
 * 对象存储同步的前端解析单测。
 *
 * ## 这组测试守住什么
 *
 * 前端读的是 Rust `ObjSyncReport` 的 **serde JSON**。`outcome` 是 serde 的
 * **外标记**枚举：单元变体是**裸字符串**（`"NoChange"`），带字段变体是
 * **对象**（`{"Committed":{"notes":3}}`）—— 写错任何一边，界面就会显示
 * `undefined` 且**不报任何错**。
 *
 * 下面的 fixture 是 **Rust 侧真实序列化输出**的形状（后端有对应单测
 * `test_obj_sync_report_json_shape_is_stable` 钉住）⇒ **两边必须同时改**。
 *
 * 运行：`npm run test:logic`（= `node --test tests/*.test.mjs`）
 */
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'

import { objOutcomeText, objReportSummary } from '../src/objstore.ts'

/** Rust `ObjSyncReport { outcome: Committed{notes:3}, … }` 的真实 JSON 形状 */
const RUST_REPORT = {
  outcome: { Committed: { notes: 3 } },
  phase_a: { requests: 2, bytes: 0, segments: 0, records: 0, notes: 0 },
  phase_b: { requests: 1, bytes: 100, segments: 0, records: 0, notes: 2 },
  phase_c: { requests: 4, bytes: 461, segments: 1, records: 3, notes: 3 },
  recovered: { requests: 0, bytes: 0, segments: 0, records: 0, notes: 0 },
  alarms: [{ code: 'LATE_RECORD_SWAP', severity: 'Info', message: '换位' }],
  committed: [['0f254a3b-e40e-446c-a0b4-e32e513e9ee2', 1]],
}

/** Rust `ObjSyncReport { outcome: NoChange, … }` 的真实 JSON 形状 */
const RUST_REPORT_NOCHANGE = {
  outcome: 'NoChange',
  phase_a: { requests: 2, bytes: 0, segments: 0, records: 0, notes: 0 },
  phase_b: { requests: 0, bytes: 0, segments: 0, records: 0, notes: 0 },
  phase_c: { requests: 0, bytes: 0, segments: 0, records: 0, notes: 0 },
  recovered: { requests: 0, bytes: 0, segments: 0, records: 0, notes: 0 },
  alarms: [],
  committed: [],
}

test('outcome：带字段变体是对象（外标记），不能当字符串读', () => {
  assert.equal(objOutcomeText(RUST_REPORT.outcome), '已提交 3 篇')
  // 反例：把它当字符串读会拿到 undefined
  assert.equal(typeof RUST_REPORT.outcome, 'object')
})

test('outcome：单元变体是裸字符串', () => {
  assert.equal(objOutcomeText(RUST_REPORT_NOCHANGE.outcome), '无变化')
  assert.equal(objOutcomeText('MetadataOnly'), '仅元数据')
  assert.equal(objOutcomeText('ColdStart'), '冷启动')
})

test('outcome：未知形态不能崩，且必须显式说「未知」', () => {
  assert.equal(objOutcomeText(undefined), '未知结果')
  assert.equal(objOutcomeText({ Weird: {} }), '未知结果')
})

test('报告摘要：三个相位的请求数与篇数都要出现在文案里', () => {
  const s = objReportSummary(RUST_REPORT)
  assert.ok(s.includes('已提交 3 篇'), s)
  assert.ok(s.includes('相位A 2 请求'), s)
  assert.ok(s.includes('相位B 落盘 2 篇'), s)
  assert.ok(s.includes('相位C 提交 3 篇'), s)
  assert.ok(s.includes('告警 1 条'), s)
})

test('报告摘要：无变化时不提告警、崩溃恢复', () => {
  const s = objReportSummary(RUST_REPORT_NOCHANGE)
  assert.ok(s.startsWith('无变化'), s)
  assert.ok(!s.includes('告警'), s)
  assert.ok(!s.includes('崩溃恢复'), s)
})

test('报告摘要：崩溃恢复重放必须被单独点出来', () => {
  const r = { ...RUST_REPORT, recovered: { requests: 2, bytes: 0, segments: 1, records: 3, notes: 0 } }
  const s = objReportSummary(r)
  assert.ok(s.includes('崩溃恢复重放 2 请求'), s)
})

test('设置页：唯一同步引擎默认启用，不再有「新引擎」勾选框', () => {
  const src = readFileSync(new URL('../src/components/SettingsView.vue', import.meta.url), 'utf8')
  assert.ok(src.includes('对象存储同步'), '设置页仍应有对象存储区块')
  assert.ok(!src.includes('对象存储同步（新引擎）'), 'GUI 只剩一种引擎，不应让用户再选')
  assert.ok(!src.includes('toggleObjEnabled'), '启用开关处理函数应已移除')
  assert.ok(src.includes('enabled: true'), '表单默认必须是启用')
  assert.ok(src.includes("region: 'us-east-1'"), '表单 region 默认必须与后端一致')
  assert.ok(src.includes('path_style: false'), '表单默认必须关闭 path-style')
  assert.ok(src.includes('isVirtualHostOnlyEndpoint'), '公有云必须自动走 virtual-hosted')
  assert.ok(!src.includes('isAliyunEndpoint'), '已扩展为公有云通用判断')
})

test('设置页：保存并同步合并成一个按钮，高级项收进「自建 MinIO」折叠区', () => {
  const src = readFileSync(new URL('../src/components/SettingsView.vue', import.meta.url), 'utf8')
  assert.ok(src.includes('@click="objSaveAndSync"'), '保存并同步入口必须在')
  for (const old of ["'测试连接'", "'保存配置'", "'探测并同步'", 'objTest', 'objConnTest']) {
    assert.ok(!src.includes(old), `已合并的旧入口必须移除：${old}`)
  }
  assert.ok(src.includes('自建 MinIO'), '高级项必须收进自建 MinIO 折叠区')
  const summaryAt = src.indexOf('<summary>自建 MinIO')
  const pathStyleAt = src.indexOf('v-model="objForm.path_style"')
  assert.ok(summaryAt >= 0 && pathStyleAt > summaryAt, 'path-style 必须在自建 MinIO 折叠区里（不是 Endpoint 行内）')
  const endpointAt = src.indexOf('v-model="objForm.endpoint"')
  assert.ok(endpointAt >= 0 && endpointAt < summaryAt, 'Endpoint 为首屏可见项，折叠区在其后')
})

test('手机端：首轮只下清单，正文走新引擎按需补齐且大笔记优先', () => {
  const src = readFileSync(new URL('../../harmony/entry/src/main/ets/pages/Index.ets', import.meta.url), 'utf8')
  assert.ok(src.includes("'metaOnly': true"), '首轮/手动同步都必须只下清单')
  assert.ok(src.includes("this.call('obj_fetch_list'"), '待补齐清单必须来自新引擎')
  assert.ok(src.includes("this.call('obj_fetch_start'"), '正文补齐必须走新引擎只读通道')
  assert.ok(src.includes('先补齐大笔记'), '必须有批量补齐入口')
  const background = src.substring(
    src.indexOf('private startBackgroundFetch'),
    src.indexOf('private stopFetchPoll'),
  )
  assert.ok(!background.includes("'note_fetch'"), '点开笔记不得再走旧引擎单篇补齐')
})

test('手机端：保存并同步单按钮 + 云端维护（压缩 / GC）入口 + 自建 MinIO 折叠', () => {
  const src = readFileSync(new URL('../../harmony/entry/src/main/ets/pages/Index.ets', import.meta.url), 'utf8')
  assert.ok(src.includes("Button('保存并同步'"), '引导页与设置页都必须用「保存并同步」单按钮')
  assert.ok(!src.includes("Button('测试并连接'"), '旧「测试并连接」按钮必须已合并')
  assert.ok(!src.includes("Button('保存并测试连接'"), '旧「保存并测试连接」按钮必须已合并')
  assert.ok(src.includes("this.runMaint('obj_compact')"), '手机端必须有压缩入口')
  assert.ok(src.includes("this.runMaint('obj_gc')"), '手机端必须有云端 GC 入口')
  assert.ok(src.includes("this.call('obj_probe'"), '探测仍是只读前置（不写云端）')
  assert.ok(src.includes('自建 MinIO 才需要'), '高级项（设备 ID / 区域）必须收进自建 MinIO 折叠区')
})
