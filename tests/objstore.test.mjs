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
