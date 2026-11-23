// 病例向导的**纯逻辑层**（零 Vue / 零 Tauri / 零 DOM）—— `CaseStudio.vue` 只做渲染与事件。
//
// 分层理由：13 节文本、六步进度、字典降级、脏数据清洗全是**可判对错**的东西，
// 放进 `.vue` 就只能靠截图验收；抽到这里可以用 `node --test` 逐条钉死。
//
// 四个模块：
// - `data.ts`   常量与查表（经脉 / 分区 / 病性 / 穴位索引 / 模板）—— 脚本生成，勿手改
// - `types.ts`  病例类型 + `blankCase()` + `normalizeCase()`（读入清洗）+ `stepDone()`
// - `text.ts`   13 节结构 → 纯文本 / Markdown / 空白模板 + 笔记标题
// - `dict.ts`   字典快照的解析与**降级**（未知 code 显示 code 本身）

export * from './data.ts'
export * from './types.ts'
export * from './text.ts'
export * from './dict.ts'
